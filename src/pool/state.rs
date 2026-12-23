//! The pool's state: one JSON file of members, starts in flight and waiting acquires, read and
//! written only under an exclusive `flock`, in a private directory below `$XDG_STATE_HOME`.
//!
//! The state caches what `boat list` reports and adds what boat cannot know: who holds a sandbox,
//! and since when. Every record a process makes for its own work is a guard: a [`Claim`] on a
//! member, a [`Ticket`] for a start in flight and a [`Waiting`] mark. Each undoes its record when
//! it goes out of scope or its [`Holder`] dies. A create with an unknown outcome keeps its slot
//! and runtime reserved through auto-stop. A claim changes only a member its process still holds.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use serde_json::{Map, Value, json};

use super::holder::Holder;
use super::shape::Opt;
use super::time::{now, now_ms};
use crate::registry;

/// The state directory below `$XDG_STATE_HOME`.
pub const DIR: &str = "drawbar/pool";
/// How long a start stays in flight, or a record no process holds stays, before it counts as
/// abandoned.
pub const STALE_SECS: u64 = 900;
/// How long a start that left the count is remembered, in milliseconds: longer than any `boat
/// limits` read that came before it can take to reach its budget check.
const LEFT_MS: u64 = 600_000;

const STATE: &str = "pool.json";
const STATE_LOCK: &str = "pool.lock";
const START_LOCK: &str = "starts.lock";
/// How long a growth reading counts: a few runs of the reaper, which takes one every minute.
const GROWTH_SECS: u64 = 300;
const REAP_LOCK: &str = "reap.lock";

/// The state directory for an environment lookup: `$XDG_STATE_HOME/drawbar/pool`, else
/// `~/.local/state/drawbar/pool`.
#[must_use]
pub fn dir_from_lookup(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let absolute = |name| var(name).filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute());
    let state = absolute("XDG_STATE_HOME").or_else(|| absolute("HOME").map(|home| home.join(".local/state")))?;
    Some(state.join(DIR))
}

/// A held `flock`, released when dropped.
#[derive(Debug)]
pub struct FileLock(#[allow(dead_code)] File);

impl FileLock {
    fn open(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_CLOEXEC).open(path)
    }

    /// Takes `path` exclusively, waiting as long as it takes.
    ///
    /// # Errors
    ///
    /// When the file cannot be opened or locked.
    pub fn exclusive(path: &Path) -> io::Result<Self> {
        let file = Self::open(path)?;
        flock(&file, FlockOperation::LockExclusive)?;
        Ok(Self(file))
    }

    /// Takes `path` exclusively if it is free within `wait`, else `None`.
    ///
    /// # Errors
    ///
    /// When the file cannot be opened or locked for another reason.
    pub fn exclusive_within(path: &Path, wait: Duration) -> io::Result<Option<Self>> {
        let file = Self::open(path)?;
        let deadline = Instant::now() + wait;
        loop {
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Some(Self(file))),
                Err(Errno::WOULDBLOCK) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                Err(Errno::WOULDBLOCK) => return Ok(None),
                Err(err) => return Err(err.into()),
            }
        }
    }
}

/// The pool's state directory.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Opens the state directory at `dir`, making it `0700` when missing.
    ///
    /// # Errors
    ///
    /// When it cannot be made, or it or a directory above it is not private to this user.
    pub fn open(dir: PathBuf) -> Result<Self, String> {
        registry::make_private(&dir).map_err(|err| format!("cannot make {}: {err}", dir.display()))?;
        registry::trusted(&dir)?;
        Ok(Self { dir })
    }

    /// The directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The state file.
    #[must_use]
    pub fn file(&self) -> PathBuf {
        self.dir.join(STATE)
    }

    /// Runs `f` on the state under the state lock, after [`Data::settle`], and writes it back.
    ///
    /// # Errors
    ///
    /// When the lock cannot be taken, or the state cannot be read or written.
    pub fn with<T>(&self, f: impl FnOnce(&mut Data) -> T) -> Result<T, String> {
        let _lock = FileLock::exclusive(&self.dir.join(STATE_LOCK))
            .map_err(|err| format!("cannot lock {}: {err}", self.dir.join(STATE_LOCK).display()))?;
        let mut data = self.load()?;
        let before = data.to_json();
        data.settle(now());
        let out = f(&mut data);
        let after = data.to_json();
        if after != before {
            self.save(&after)?;
        }
        Ok(out)
    }

    /// The state, read under the state lock and settled, without writing it.
    ///
    /// # Errors
    ///
    /// When the lock cannot be taken or the state cannot be read.
    pub fn read(&self) -> Result<Data, String> {
        let _lock = FileLock::exclusive(&self.dir.join(STATE_LOCK))
            .map_err(|err| format!("cannot lock {}: {err}", self.dir.join(STATE_LOCK).display()))?;
        let mut data = self.load()?;
        data.settle(now());
        Ok(data)
    }

    /// The start lock, held while a start is checked against the budget and recorded, taken within `wait`.
    ///
    /// # Errors
    ///
    /// When it cannot be opened, or another process held it for all of `wait`.
    pub fn start_lock(&self, wait: Duration) -> Result<FileLock, String> {
        let path = self.dir.join(START_LOCK);
        match FileLock::exclusive_within(&path, wait) {
            Ok(Some(lock)) => Ok(lock),
            Ok(None) => Err(format!("another process held the boat start lock for {} s", wait.as_secs())),
            Err(err) => Err(format!("cannot lock {}: {err}", path.display())),
        }
    }

    /// The reaper lock if no other reap holds it.
    ///
    /// # Errors
    ///
    /// When it cannot be opened or locked.
    pub fn reap_lock(&self) -> Result<Option<FileLock>, String> {
        let path = self.dir.join(REAP_LOCK);
        FileLock::exclusive_within(&path, Duration::ZERO)
            .map_err(|err| format!("cannot lock {}: {err}", path.display()))
    }

    fn load(&self) -> Result<Data, String> {
        let path = self.file();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Data::default()),
            Err(err) => return Err(unreadable(&path, &err.to_string())),
        };
        let value: Value = serde_json::from_str(&text).map_err(|err| unreadable(&path, &err.to_string()))?;
        Data::from_json(&value).map_err(|why| unreadable(&path, &why))
    }

    fn save(&self, value: &Value) -> Result<(), String> {
        let path = self.file();
        let tmp = self.dir.join(format!(".{STATE}.{}", std::process::id()));
        let write = || -> io::Result<()> {
            let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            file.write_all(serde_json::to_string_pretty(value).unwrap_or_default().as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&tmp, &path)
        };
        write().map_err(|err| {
            let _ = fs::remove_file(&tmp);
            format!("cannot write {}: {err}", path.display())
        })
    }
}

fn unreadable(path: &Path, why: &str) -> String {
    format!("the pool state {} is unreadable ({why}); move it aside and run `drawbar pool reap`", path.display())
}

/// Which class of the pool a member belongs to, and what identifies it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// An agent's sandbox, pooled by the shape of its `boat new`.
    Agent {
        /// The shape's id.
        shape: String,
        /// The options `boat new` was given.
        options: Vec<Opt>,
    },
    /// A cargo-lane slot.
    Cargo {
        /// The repository as `OWNER/REPO`.
        slug: String,
        /// The slot's number.
        slot: u32,
    },
    /// A sandbox cargo-lane creates for one run, one mutants shard or one golden build, which is
    /// never handed out again.
    OneShot,
}

impl Class {
    /// `agent`, `cargo` or `oneshot`.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Agent { .. } => "agent",
            Self::Cargo { .. } => "cargo",
            Self::OneShot => "oneshot",
        }
    }

    /// Whether only cargo-lane takes and hands back sandboxes of this class.
    #[must_use]
    pub fn lane(&self) -> bool {
        matches!(self, Self::Cargo { .. } | Self::OneShot)
    }
}

/// What a member is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nobody holds it.
    Free,
    /// An acquire handed it out.
    Leased,
    /// A process is starting it, or checking it before handing it out.
    Starting,
    /// A process is stopping or deleting it.
    Stopping,
}

impl Status {
    /// Its name in the state file.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Leased => "leased",
            Self::Starting => "starting",
            Self::Stopping => "stopping",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "free" => Self::Free,
            "leased" => Self::Leased,
            "starting" => Self::Starting,
            "stopping" => Self::Stopping,
            _ => return None,
        })
    }
}

/// One pooled sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// Its boat id, `None` while its create is under way.
    pub id: Option<String>,
    /// Its name in boat.
    pub name: String,
    /// Its class.
    pub class: Class,
    /// What it is doing.
    pub status: Status,
    /// Whether boat last reported it running.
    pub running: bool,
    /// When the pool created it, or first saw it.
    pub created: u64,
    /// When it was last handed back.
    pub released: u64,
    /// When its status last changed.
    pub since: u64,
    /// The process that holds it: the caller of a lease, or the process starting or stopping it.
    pub holder: Option<Holder>,
    /// When a lease no process holds ends.
    pub lease_until: Option<u64>,
    /// Charged through the remote auto-stop, even between leases.
    pub budget_until: Option<u64>,
    /// The sandbox size at admission, in half-units.
    pub budget_halves: Option<u64>,
    /// A replacement holds its budget before the old slot is deleted, while no create can be in flight.
    pub awaiting_delete: bool,
    /// When the lease was last used.
    pub last_active: Option<u64>,
    /// The token of the lease it is under, which `drawbar pool release` names to end that lease
    /// and no later one.
    pub lease: Option<String>,
    /// Who the `boat` shim leased it to: a digest of the caller's agent session, or of its working
    /// directory, so only that caller hands this lease back.
    pub owner: Option<String>,
    /// The `--name` its lessee gave `boat new`, which the shim takes for its id from that lessee.
    pub alias: Option<String>,
    /// The group its lessee acquired it for (`--group`), which counts it against that group's limits.
    pub group: Option<String>,
    /// The processes running a boat command in it through the `boat` shim, which keep its lease
    /// from ending while they run.
    pub users: Vec<Holder>,
    /// Whether it is to be deleted once nobody holds it.
    pub retire: bool,
    /// The snapshot it was created from, when the pool created it.
    pub from: Option<String>,
    /// The digest of the manifest cargo-lane last synced into a slot, which the next sync trusts.
    pub manifest: Option<String>,
}

impl Member {
    /// Its key in the state: its id, or `pending-<name>` while it has none.
    #[must_use]
    pub fn key(&self) -> String {
        self.id.clone().unwrap_or_else(|| format!("pending-{}", self.name))
    }

    /// A fresh member about to be created, held by `holder`.
    #[must_use]
    pub fn pending(name: String, class: Class, holder: Holder, from: Option<String>) -> Self {
        let t = now();
        Self {
            id: None,
            name,
            class,
            status: Status::Starting,
            running: false,
            created: t,
            released: t,
            since: t,
            holder: Some(holder),
            lease_until: None,
            budget_until: None,
            budget_halves: None,
            awaiting_delete: false,
            last_active: None,
            lease: None,
            owner: None,
            alias: None,
            group: None,
            users: Vec::new(),
            retire: false,
            from,
            manifest: None,
        }
    }

    /// Whether nobody holds it and it is not marked for deletion.
    #[must_use]
    pub fn available(&self) -> bool {
        self.status == Status::Free && !self.retire
    }

    /// The `boat run` whose command it was leased for: the one kind of lease a process holds for an
    /// agent the shim knows.
    #[must_use]
    pub fn run(&self) -> Option<Holder> {
        self.holder.filter(|_| self.status == Status::Leased && self.owner.is_some())
    }

    /// Whether it serves one lease only: a one-shot sandbox, and an agent sandbox made with
    /// `--no-env`, since boat clears credential files only when it creates a sandbox.
    fn single_use(&self) -> bool {
        match &self.class {
            Class::Agent { options, .. } => options.iter().any(|(name, _)| name == "--no-env"),
            Class::Cargo { .. } => false,
            Class::OneShot => true,
        }
    }

    pub(super) fn confirm_running(&mut self, t: u64) {
        self.budget_until = self.budget_until.map(|end| end.saturating_add(t.saturating_sub(self.since)));
        self.since = t;
        self.running = true;
    }

    fn keep_unconfirmed(&mut self, t: u64) -> bool {
        if self.awaiting_delete {
            return false;
        }
        let Some(until) = self.budget_until else { return false };
        if !self.retire {
            // Boat may have created it at any point during the call, including after the caller died.
            self.budget_until = Some(until.saturating_add(super::boat::limit::START.as_secs()));
            self.holder = None;
            self.retire = true;
        }
        self.budget_until.is_some_and(|end| t < end)
    }

    /// Marks it as being started or checked, or stopped, by `holder`.
    pub fn take(&mut self, status: Status, holder: Holder) {
        self.status = status;
        self.holder = Some(holder);
        self.since = now();
    }

    /// Frees it: held by nobody, with no lease, its last use unchanged.
    pub fn free(&mut self) {
        self.status = Status::Free;
        self.holder = None;
        self.lease_until = None;
        self.last_active = None;
        self.lease = None;
        self.owner = None;
        self.alias = None;
        self.group = None;
        self.users.clear();
        self.since = now();
    }

    /// Hands it back: free, and last used now. A single-use sandbox is marked for deletion, and so
    /// is one a command still runs in, so that command never reaches the next agent's work.
    pub fn release(&mut self) {
        self.retire |= self.single_use() || self.users.iter().any(Holder::alive);
        self.free();
        self.released = self.since;
    }

    fn to_json(&self) -> Value {
        let mut out = json!({
            "name": self.name,
            "class": self.class.name(),
            "status": self.status.name(),
            "running": self.running,
            "created": self.created,
            "released": self.released,
            "since": self.since,
            "retire": self.retire,
        });
        let map = out.as_object_mut().expect("an object");
        if let Some(id) = &self.id {
            map.insert("id".into(), json!(id));
        }
        match &self.class {
            Class::Agent { shape, options } => {
                map.insert("shape".into(), json!(shape));
                map.insert("options".into(), json!(options.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()));
            }
            Class::Cargo { slug, slot } => {
                map.insert("slug".into(), json!(slug));
                map.insert("slot".into(), json!(slot));
            }
            Class::OneShot => {}
        }
        if let Some(holder) = &self.holder {
            map.insert("holder".into(), holder.to_json());
        }
        if let Some(until) = self.lease_until {
            map.insert("leaseUntil".into(), json!(until));
        }
        if let Some(until) = self.budget_until {
            map.insert("budgetUntil".into(), json!(until));
        }
        if let Some(halves) = self.budget_halves {
            map.insert("budgetHalves".into(), json!(halves));
        }
        if self.awaiting_delete {
            map.insert("awaitingDelete".into(), Value::Bool(true));
        }
        if let Some(active) = self.last_active {
            map.insert("lastActive".into(), json!(active));
        }
        if let Some(from) = &self.from {
            map.insert("from".into(), json!(from));
        }
        if let Some(manifest) = &self.manifest {
            map.insert("manifest".into(), json!(manifest));
        }
        if let Some(lease) = &self.lease {
            map.insert("lease".into(), json!(lease));
        }
        if let Some(owner) = &self.owner {
            map.insert("owner".into(), json!(owner));
        }
        if let Some(alias) = &self.alias {
            map.insert("alias".into(), json!(alias));
        }
        if let Some(group) = &self.group {
            map.insert("group".into(), json!(group));
        }
        if !self.users.is_empty() {
            map.insert("users".into(), json!(self.users.iter().map(Holder::to_json).collect::<Vec<_>>()));
        }
        out
    }

    fn from_json(key: &str, value: &Value) -> Option<Self> {
        let o = value.as_object()?;
        let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
        let number = |k: &str| o.get(k).and_then(Value::as_u64);
        let opt_number = |k: &str| match o.get(k) {
            None | Some(Value::Null) => Some(None),
            Some(v) => v.as_u64().map(Some),
        };
        let class = match o.get("class")?.as_str()? {
            "agent" => {
                let options = o
                    .get("options")?
                    .as_array()?
                    .iter()
                    .map(|pair| {
                        let pair = pair.as_array().filter(|p| p.len() == 2)?;
                        let value = match &pair[1] {
                            Value::Null => None,
                            v => Some(v.as_str()?.to_owned()),
                        };
                        Some((pair[0].as_str()?.to_owned(), value))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Class::Agent { shape: text("shape")?, options }
            }
            "cargo" => Class::Cargo { slug: text("slug")?, slot: u32::try_from(number("slot")?).ok()? },
            "oneshot" => Class::OneShot,
            _ => return None,
        };
        let member = Self {
            id: text("id"),
            name: text("name")?,
            class,
            status: Status::parse(o.get("status")?.as_str()?)?,
            running: o.get("running")?.as_bool()?,
            created: number("created")?,
            released: number("released")?,
            since: number("since")?,
            holder: match o.get("holder") {
                None | Some(Value::Null) => None,
                Some(v) => Some(Holder::from_json(v)?),
            },
            lease_until: opt_number("leaseUntil")?,
            budget_until: opt_number("budgetUntil")?,
            budget_halves: opt_number("budgetHalves")?,
            awaiting_delete: match o.get("awaitingDelete") {
                Some(v) => v.as_bool()?,
                None => false,
            },
            last_active: opt_number("lastActive")?,
            lease: text("lease"),
            owner: text("owner"),
            alias: text("alias"),
            group: text("group"),
            users: match o.get("users") {
                None | Some(Value::Null) => Vec::new(),
                Some(v) => v.as_array()?.iter().map(Holder::from_json).collect::<Option<_>>()?,
            },
            retire: o.get("retire")?.as_bool()?,
            from: text("from"),
            manifest: text("manifest"),
        };
        (member.key() == key).then_some(member)
    }
}

/// Which reserve a start counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// cargo-lane's slots.
    Cargo,
    /// Every other agent's sandboxes.
    Agent,
    /// A batch of mutants shards, which can wait.
    Mutants,
}

impl Policy {
    /// Its name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Agent => "agent",
            Self::Mutants => "mutants",
        }
    }

    /// Whether its starts can wait for a class an agent is waiting on.
    #[must_use]
    pub fn can_wait(self) -> bool {
        self == Self::Mutants
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "cargo" => Self::Cargo,
            "agent" => Self::Agent,
            "mutants" => Self::Mutants,
            _ => return None,
        })
    }
}

/// Starts counted against the day's budget that boat may not count yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// Its token.
    pub token: String,
    /// The reserve it counted against.
    pub policy: Policy,
    /// How many starts.
    pub count: u64,
    /// The process making them; `None` keeps the record until [`STALE_SECS`] pass.
    pub holder: Option<Holder>,
    /// When it was recorded.
    pub at: u64,
}

/// An acquire waiting for a sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiter {
    /// The class it waits in.
    pub policy: Policy,
    /// The waiting process.
    pub holder: Holder,
    /// When it started waiting.
    pub at: u64,
}

/// Starts that left the count: boat counts them by now, but a `boat limits` read before they left
/// may not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    /// When they left, in milliseconds since the epoch.
    pub at_ms: u64,
    /// How many starts.
    pub count: u64,
}

/// How far the agent class's limits had grown when a process last read `boat limits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Growth {
    /// The percentage of each limit.
    pub percent: u64,
    /// When it was read.
    pub at: u64,
}

/// Everything in the state file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    /// Members by [`Member::key`].
    pub members: BTreeMap<String, Member>,
    /// Starts in flight.
    pub starts: Vec<Start>,
    /// Starts that left the count lately.
    pub left: Vec<Left>,
    /// Acquires waiting.
    pub waiters: Vec<Waiter>,
    /// The last growth recorded.
    pub growth: Option<Growth>,
}

impl Data {
    /// Drops a dead process's starts, waits and uncharged creates, and frees its claims. Holds
    /// unconfirmed creates through auto-stop. Drops a start after [`STALE_SECS`] too. Ends a lease no process
    /// holds once it is over. Marks for deletion a sandbox whose `boat run` died before it handed
    /// the sandbox back, since its command may still run there, and a free single-use one.
    pub fn settle(&mut self, t: u64) {
        let held = |holder: Option<&Holder>, at: u64| match holder {
            Some(holder) => holder.alive(),
            None => t.saturating_sub(at) < STALE_SECS,
        };
        let ms = now_ms();
        self.end_starts(ms, |s| !(t.saturating_sub(s.at) < STALE_SECS && s.holder.as_ref().is_none_or(Holder::alive)));
        self.left.retain(|l| ms.saturating_sub(l.at_ms) < LEFT_MS);
        self.waiters.retain(|w| w.holder.alive());
        self.members
            .retain(|_, m| m.id.is_some() || (!m.retire && held(m.holder.as_ref(), m.since)) || m.keep_unconfirmed(t));
        for m in self.members.values_mut() {
            if m.id.is_none() {
                continue;
            }
            m.users.retain(Holder::alive);
            if m.status == Status::Leased && !m.users.is_empty() {
                m.last_active = Some(t);
            }
            let abandoned = match m.status {
                Status::Free => false,
                Status::Starting | Status::Stopping => !held(m.holder.as_ref(), m.since),
                Status::Leased => match &m.holder {
                    Some(holder) => !holder.alive(),
                    None => m.users.is_empty() && m.lease_until.is_some_and(|until| t >= until),
                },
            };
            if abandoned && m.status == Status::Leased {
                m.retire |= m.run().is_some();
                m.release();
            } else if abandoned {
                m.free();
            }
            m.retire |= m.status == Status::Free && m.single_use();
        }
    }

    /// The percentage the agent class's limits have grown to, 100 once the last reading is older
    /// than [`GROWTH_SECS`]. A lowered ceiling takes effect even before the next reading.
    #[must_use]
    pub fn grown(&self, t: u64, max_growth: u64) -> u64 {
        self.growth
            .filter(|g| t.saturating_sub(g.at) < GROWTH_SECS)
            .map_or(100, |g| g.percent.clamp(100, max_growth.max(1).saturating_mul(100)))
    }

    /// Starts in flight, all classes together.
    #[must_use]
    pub fn in_flight(&self) -> u64 {
        self.starts.iter().map(|s| s.count).sum()
    }

    /// Starts a `boat limits` read begun at `read_ms` may not count: those in flight, and those
    /// that left the count since it began.
    #[must_use]
    pub fn in_flight_since(&self, read_ms: u64) -> u64 {
        self.in_flight() + self.left.iter().filter(|l| l.at_ms >= read_ms).map(|l| l.count).sum::<u64>()
    }

    /// Takes the starts `gone` picks out of the count, and remembers that they left at `ms`.
    pub fn end_starts(&mut self, ms: u64, gone: impl Fn(&Start) -> bool) -> u64 {
        let (ended, kept): (Vec<Start>, Vec<Start>) =
            std::mem::take(&mut self.starts).into_iter().partition(|s| gone(s));
        self.starts = kept;
        let count = ended.iter().map(|s| s.count).sum();
        if count > 0 {
            self.left.push(Left { at_ms: ms, count });
        }
        count
    }

    /// Moves one start of the mutants batch `batch` into a start of its own that `holder` makes, so
    /// it leaves the count once boat answers that start, and returns the new start's token. The
    /// batch keeps its record, with one start fewer, until it ends.
    ///
    /// # Errors
    ///
    /// When no mutants batch has that token, or it has no start left.
    pub fn draw(&mut self, batch: &str, holder: Holder) -> Result<String, String> {
        let found = self.starts.iter_mut().find(|s| s.token == batch && s.policy == Policy::Mutants);
        let start = found.ok_or_else(|| format!("no mutants batch {batch} is counted now"))?;
        if start.count == 0 {
            return Err(format!("mutants batch {batch} has started every sandbox it counted"));
        }
        start.count -= 1;
        let token = token("start");
        self.starts.push(Start {
            token: token.clone(),
            policy: Policy::Mutants,
            count: 1,
            holder: Some(holder),
            at: now(),
        });
        Ok(token)
    }

    /// Whether an acquire that an agent is waiting on is waiting.
    #[must_use]
    pub fn interactive_waiting(&self) -> bool {
        self.waiters.iter().any(|w| !w.policy.can_wait())
    }

    /// The member whose id or name is `reference`.
    #[must_use]
    pub fn find(&self, reference: &str) -> Option<&Member> {
        self.members.get(reference).or_else(|| self.members.values().find(|m| m.name == reference))
    }

    /// The member whose id or name is `reference`, or else the one `owner` leased under that
    /// alias most recently.
    #[must_use]
    pub fn find_for(&self, reference: &str, owner: &str) -> Option<&Member> {
        self.find(reference).or_else(|| {
            self.members
                .values()
                .filter(|m| m.alias.as_deref() == Some(reference) && m.owner.as_deref() == Some(owner))
                .max_by_key(|m| m.since)
        })
    }

    fn to_json(&self) -> Value {
        let (oneshots, members): (Map<String, Value>, Map<String, Value>) =
            self.members.iter().map(|(k, m)| (k.clone(), m.to_json())).partition(|(_, m)| m["class"] == "oneshot");
        let starts: Vec<Value> = self
            .starts
            .iter()
            .map(|s| {
                json!({
                    "token": s.token, "class": s.policy.name(), "count": s.count,
                    "holder": s.holder.map(|h| h.to_json()), "at": s.at,
                })
            })
            .collect();
        let waiters: Vec<Value> = self
            .waiters
            .iter()
            .map(|w| json!({ "class": w.policy.name(), "holder": w.holder.to_json(), "at": w.at }))
            .collect();
        let left: Vec<Value> = self.left.iter().map(|l| json!({ "atMs": l.at_ms, "count": l.count })).collect();
        json!({
            "version": 1, "members": members, "oneshots": oneshots, "starts": starts, "left": left, "waiters": waiters,
            "growth": self.growth.map(|g| json!({ "percent": g.percent, "at": g.at })),
        })
    }

    fn from_json(value: &Value) -> Result<Self, String> {
        if value.get("version").and_then(Value::as_u64) != Some(1) {
            return Err("it is not version 1".to_owned());
        }
        let members = value.get("members").and_then(Value::as_object).ok_or("it has no members")?;
        let oneshots = match value.get("oneshots") {
            None => None,
            Some(v) => Some(v.as_object().ok_or("its oneshots are malformed")?),
        };
        let members = members
            .iter()
            .chain(oneshots.into_iter().flatten())
            .map(|(k, v)| Member::from_json(k, v).map(|m| (k.clone(), m)).ok_or(format!("member {k} is malformed")))
            .collect::<Result<_, _>>()?;
        let list = |key: &str| value.get(key).and_then(Value::as_array).ok_or(format!("it has no {key}"));
        let starts = list("starts")?
            .iter()
            .map(|s| {
                Some(Start {
                    token: s.get("token")?.as_str()?.to_owned(),
                    policy: Policy::parse(s.get("class")?.as_str()?)?,
                    count: s.get("count")?.as_u64()?,
                    holder: match s.get("holder")? {
                        Value::Null => None,
                        v => Some(Holder::from_json(v)?),
                    },
                    at: s.get("at")?.as_u64()?,
                })
            })
            .collect::<Option<_>>()
            .ok_or("a start in flight is malformed")?;
        let waiters = list("waiters")?
            .iter()
            .map(|w| {
                Some(Waiter {
                    policy: Policy::parse(w.get("class")?.as_str()?)?,
                    holder: Holder::from_json(w.get("holder")?)?,
                    at: w.get("at")?.as_u64()?,
                })
            })
            .collect::<Option<_>>()
            .ok_or("a waiting acquire is malformed")?;
        let left = match value.get("left") {
            None => Vec::new(),
            Some(left) => left
                .as_array()
                .ok_or("it has no left")?
                .iter()
                .map(|l| Some(Left { at_ms: l.get("atMs")?.as_u64()?, count: l.get("count")?.as_u64()? }))
                .collect::<Option<_>>()
                .ok_or("a start that left is malformed")?,
        };
        let growth = value
            .get("growth")
            .and_then(|g| Some(Growth { percent: g.get("percent")?.as_u64()?, at: g.get("at")?.as_u64()? }));
        Ok(Self { members, starts, left, waiters, growth })
    }
}

/// A member this process is starting, checking or stopping. Dropped armed, it goes back to free,
/// or out of the state when its create never got an id. Once another process holds the member,
/// the claim changes nothing.
#[derive(Debug)]
pub struct Claim<'s> {
    store: &'s Store,
    key: String,
    holder: Holder,
    armed: bool,
}

impl<'s> Claim<'s> {
    /// A claim on the member at `key`, which `holder`, this process, has just taken under the
    /// state lock.
    #[must_use]
    pub fn new(store: &'s Store, key: String, holder: Holder) -> Self {
        Self { store, key, holder, armed: true }
    }

    /// The member's key.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    fn ours(&self, m: &Member) -> bool {
        matches!(m.status, Status::Starting | Status::Stopping) && m.holder == Some(self.holder)
    }

    /// Whether this process still holds the member.
    #[must_use]
    pub fn held(&self) -> bool {
        self.store.read().is_ok_and(|d| d.members.get(&self.key).is_some_and(|m| self.ours(m)))
    }

    /// Gives the pending member its boat id.
    ///
    /// # Errors
    ///
    /// When the state cannot be read or written.
    pub fn set_id(&mut self, id: &str) -> Result<(), String> {
        let old = self.key.clone();
        let moved = self.store.with(|d| {
            if !d.members.get(&old).is_some_and(|m| self.ours(m)) {
                return None;
            }
            let mut m = d.members.remove(&old)?;
            m.confirm_running(now());
            d.members.insert(id.to_owned(), Member { id: Some(id.to_owned()), ..m });
            Some(())
        })?;
        moved.ok_or_else(|| format!("the pool lost track of {old}"))?;
        id.clone_into(&mut self.key);
        Ok(())
    }

    /// Ends the claim with `f`'s change to the member, under the state lock.
    ///
    /// # Errors
    ///
    /// When the state cannot be read or written, or the member is gone; the claim is undone then.
    pub fn finish<T>(mut self, f: impl FnOnce(&mut Member) -> T) -> Result<T, String> {
        let key = self.key.clone();
        let out = self.store.with(|d| d.members.get_mut(&key).filter(|m| self.ours(m)).map(f))?;
        let out = out.ok_or_else(|| format!("the pool lost track of {key}"))?;
        self.armed = false;
        Ok(out)
    }

    /// Ends the claim by dropping the member from the state.
    ///
    /// # Errors
    ///
    /// When the state cannot be read or written.
    pub fn forget(mut self) -> Result<(), String> {
        let key = self.key.clone();
        self.store.with(|d| {
            if d.members.get(&key).is_some_and(|m| self.ours(m)) {
                d.members.remove(&key);
            }
        })?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let key = self.key.clone();
        let _ = self.store.with(|d| {
            let Some(m) = d.members.get_mut(&key).filter(|m| self.ours(m)) else { return };
            if m.id.is_none() {
                if !m.keep_unconfirmed(now()) {
                    d.members.remove(&key);
                }
            } else {
                m.free();
            }
        });
    }
}

/// Starts this process counted against the budget. Dropped armed, they leave the count.
#[derive(Debug)]
pub struct Ticket<'s> {
    store: &'s Store,
    token: String,
    armed: bool,
}

impl<'s> Ticket<'s> {
    /// The ticket for the start recorded under `token`.
    #[must_use]
    pub fn new(store: &'s Store, token: String) -> Self {
        Self { store, token, armed: true }
    }

    /// Leaves the starts counted after this process lets go, until their holder exits, `drawbar pool
    /// release` names the token, or [`STALE_SECS`] pass.
    #[must_use]
    pub fn keep(mut self) -> String {
        self.armed = false;
        self.token.clone()
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if self.armed {
            let token = self.token.clone();
            let _ = self.store.with(|d| d.end_starts(now_ms(), |s| s.token == token));
        }
    }
}

/// This process waiting for a sandbox, which a class that can wait yields to. Dropped, it stops.
#[derive(Debug)]
pub struct Waiting<'s> {
    store: &'s Store,
    holder: Holder,
}

impl<'s> Waiting<'s> {
    /// Records `holder` waiting in `policy`.
    ///
    /// # Errors
    ///
    /// When the state cannot be read or written.
    pub fn begin(store: &'s Store, policy: Policy, holder: Holder) -> Result<Self, String> {
        store.with(|d| d.waiters.push(Waiter { policy, holder, at: now() }))?;
        Ok(Self { store, holder })
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let holder = self.holder;
        let _ = self.store.with(|d| d.waiters.retain(|w| w.holder != holder));
    }
}

/// A token for a `kind` record, such as a start or a lease: this process's id and the time in
/// nanoseconds.
#[must_use]
pub fn token(kind: &str) -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{kind}-{}-{nanos}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (Store, PathBuf) {
        let base = std::env::temp_dir().join(format!("drawbar-pool-state-{}-{}", std::process::id(), token("test")));
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        (Store::open(base.join("pool")).unwrap(), base)
    }

    fn cargo(slot: u32) -> Class {
        Class::Cargo { slug: "acme/widgets".to_owned(), slot }
    }

    #[test]
    fn cached_growth_respects_the_current_ceiling() {
        let data = Data { growth: Some(Growth { at: 10, percent: 250 }), ..Data::default() };
        assert_eq!(data.grown(11, 3), 250);
        assert_eq!(data.grown(11, 2), 200);
        assert_eq!(data.grown(11, 1), 100);
        assert_eq!(data.grown(10 + GROWTH_SECS, 3), 100);
    }

    #[test]
    fn members_round_trip_through_the_file() {
        let (store, base) = store();
        let me = Holder::me().unwrap();
        let options = vec![("--type".to_owned(), Some("large".to_owned())), ("--no-env".to_owned(), None)];
        store
            .with(|d| {
                let mut a = Member::pending(
                    "pool-any-abcd1234-01".into(),
                    Class::Agent { shape: "abcd1234".into(), options },
                    me,
                    None,
                );
                a.id = Some("bx_a".into());
                a.status = Status::Leased;
                a.lease_until = Some(now() + 60);
                let mut c =
                    Member::pending("pool-cargo-widgets-01".into(), cargo(1), me, Some("golden-widgets".into()));
                c.id = Some("bx_c".into());
                d.members.insert(a.key(), a);
                d.members.insert(c.key(), c);
                d.starts.push(Start {
                    token: token("start"),
                    policy: Policy::Mutants,
                    count: 8,
                    holder: Some(me),
                    at: now(),
                });
            })
            .unwrap();
        let data = store.read().unwrap();
        assert_eq!(data.members.len(), 2);
        assert_eq!(data.find("pool-cargo-widgets-01").unwrap().from.as_deref(), Some("golden-widgets"));
        assert_eq!(data.find("bx_a").unwrap().status, Status::Leased);
        assert_eq!(data.in_flight(), 8);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn one_shot_sandboxes_are_kept_apart_from_the_members_older_releases_read() {
        let (store, base) = store();
        let me = Holder::me().unwrap();
        store
            .with(|d| {
                let mut o = Member::pending("cargo-lane-run-widgets-1796378400-42".into(), Class::OneShot, me, None);
                o.id = Some("bx_o".into());
                let mut c = Member::pending("pool-cargo-widgets-01".into(), cargo(1), me, None);
                c.id = Some("bx_c".into());
                d.members.insert(o.key(), o);
                d.members.insert(c.key(), c);
            })
            .unwrap();
        let raw: Value = serde_json::from_str(&fs::read_to_string(store.file()).unwrap()).unwrap();
        let classes = |key: &str| -> Vec<String> {
            raw[key].as_object().unwrap().values().map(|m| m["class"].as_str().unwrap().to_owned()).collect()
        };
        assert_eq!(classes("members"), ["cargo"]);
        assert_eq!(classes("oneshots"), ["oneshot"]);
        let data = store.read().unwrap();
        assert_eq!(data.members.len(), 2);
        assert_eq!(data.find("bx_o").unwrap().class, Class::OneShot);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn guards_undo_their_records_when_dropped() {
        let (store, base) = store();
        let me = Holder::me().unwrap();
        store
            .with(|d| {
                d.members.insert(
                    "pending-pool-cargo-widgets-02".into(),
                    Member::pending("pool-cargo-widgets-02".into(), cargo(2), me, None),
                )
            })
            .unwrap();
        drop(Claim::new(&store, "pending-pool-cargo-widgets-02".into(), me));
        assert!(store.read().unwrap().members.is_empty());

        store
            .with(|d| {
                let mut m = Member::pending("pool-cargo-widgets-01".into(), cargo(1), me, None);
                m.id = Some("bx_1".into());
                d.members.insert("bx_1".into(), m);
                d.starts.push(Start {
                    token: "t1".into(),
                    policy: Policy::Cargo,
                    count: 1,
                    holder: Some(me),
                    at: now(),
                });
            })
            .unwrap();
        drop(Claim::new(&store, "bx_1".into(), me));
        drop(Ticket::new(&store, "t1".into()));
        {
            let _waiting = Waiting::begin(&store, Policy::Agent, me).unwrap();
            assert!(store.read().unwrap().interactive_waiting());
        }
        let data = store.read().unwrap();
        assert_eq!(data.members["bx_1"].status, Status::Free);
        assert!(data.starts.is_empty() && data.waiters.is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_create_interrupted_after_getting_its_id_still_counts_as_running() {
        let (store, base) = store();
        let me = Holder::me().unwrap();
        let mut m = Member::pending("slot".into(), cargo(1), me, None);
        m.since -= 30;
        m.budget_until = Some(m.since + 3600);
        m.budget_halves = Some(4);
        store.with(|d| d.members.insert(m.key(), m)).unwrap();
        let mut claim = Claim::new(&store, "pending-slot".into(), me);
        let t = now();
        claim.set_id("bx_1").unwrap();
        drop(claim);
        let data = store.read().unwrap();
        let member = &data.members["bx_1"];
        assert!(member.running);
        assert!(member.budget_until.unwrap() >= t + 3600);
        assert_eq!(member.status, Status::Free);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn an_interrupted_create_holds_one_reservation_until_auto_stop() {
        let me = Holder::me().unwrap();
        let dead = Holder { start: me.start + 1, ..me };
        let mut m = Member::pending("slot".into(), cargo(1), dead, None);
        let t = m.since;
        m.budget_until = Some(t + 3600);
        m.budget_halves = Some(4);
        let mut d = Data::default();
        d.members.insert(m.key(), m);
        d.settle(t + 10);
        let pending = &d.members["pending-slot"];
        assert!(pending.retire && pending.holder.is_none());
        assert_eq!(pending.status, Status::Starting);
        let end = pending.budget_until.unwrap();
        assert!(end >= t + 3610);
        d.settle(end - 1);
        assert_eq!(d.members["pending-slot"].budget_until, Some(end));
        d.settle(end);
        assert!(d.members.is_empty());
    }

    #[test]
    fn settle_frees_what_dead_processes_held() {
        let me = Holder::me().unwrap();
        let dead = Holder { start: me.start + 1, ..me };
        let t = now();
        let mut d = Data::default();
        let mut leased = Member::pending("a".into(), cargo(1), dead, None);
        leased.id = Some("bx_1".into());
        leased.status = Status::Leased;
        let mut timed = Member::pending("b".into(), cargo(2), me, None);
        timed.id = Some("bx_2".into());
        timed.status = Status::Leased;
        timed.holder = None;
        timed.lease_until = Some(t - 1);
        let mut live = Member::pending("c".into(), cargo(3), me, None);
        live.id = Some("bx_3".into());
        live.status = Status::Leased;
        d.members.insert("bx_1".into(), leased);
        d.members.insert("bx_2".into(), timed);
        d.members.insert("bx_3".into(), live);
        d.members.insert("pending-d".into(), Member::pending("d".into(), cargo(4), dead, None));
        d.starts.push(Start { token: "old".into(), policy: Policy::Agent, count: 1, holder: None, at: t - STALE_SECS });
        d.starts.push(Start { token: "dead".into(), policy: Policy::Agent, count: 1, holder: Some(dead), at: t });
        d.settle(t);
        assert_eq!(d.members["bx_1"].status, Status::Free);
        assert_eq!(d.members["bx_2"].status, Status::Free);
        assert_eq!(d.members["bx_3"].status, Status::Leased);
        assert!(!d.members.contains_key("pending-d"));
        assert!(d.starts.is_empty());
    }

    #[test]
    fn a_live_user_keeps_a_lease_past_its_end_and_a_no_env_sandbox_retires_on_release() {
        let me = Holder::me().unwrap();
        let dead = Holder { start: me.start + 1, ..me };
        let t = now();
        let agent = |options| Class::Agent { shape: "abcd1234".into(), options };
        let mut d = Data::default();
        for (key, users) in [("bx_1", vec![me, dead]), ("bx_2", vec![dead])] {
            let mut m = Member::pending(key.into(), agent(vec![("--no-env".to_owned(), None)]), me, None);
            m.id = Some(key.into());
            m.status = Status::Leased;
            m.holder = None;
            m.lease_until = Some(t - 1);
            m.last_active = Some(t - 600);
            m.users = users;
            d.members.insert(key.into(), m);
        }
        d.settle(t);
        let kept = &d.members["bx_1"];
        assert_eq!((kept.status, kept.users.clone(), kept.last_active), (Status::Leased, vec![me], Some(t)));
        let ended = &d.members["bx_2"];
        assert_eq!((ended.status, ended.retire, ended.users.is_empty()), (Status::Free, true, true));
        let back: Data = Data::from_json(&d.to_json()).unwrap();
        assert_eq!(back.members["bx_1"].users, vec![me]);
    }

    #[test]
    fn a_start_that_left_after_a_limits_read_still_counts_for_it() {
        let me = Holder::me().unwrap();
        let dead = Holder { start: me.start + 1, ..me };
        let read_ms = now_ms();
        let mut d = Data::default();
        for (token, holder) in [("done", Some(me)), ("dead", Some(dead))] {
            d.starts.push(Start { token: token.into(), policy: Policy::Agent, count: 1, holder, at: now() });
        }
        assert_eq!(d.end_starts(now_ms(), |s| s.token == "done"), 1);
        d.settle(now());
        assert_eq!(d.in_flight(), 0);
        assert_eq!(d.in_flight_since(read_ms), 2);
        assert_eq!(d.in_flight_since(now_ms() + 1), 0);
        d.left.push(Left { at_ms: now_ms() - LEFT_MS, count: 3 });
        d.settle(now());
        assert_eq!(d.in_flight_since(0), 2);
    }

    #[test]
    fn a_shard_moves_one_counted_start_of_its_batch_to_its_own() {
        let me = Holder::me().unwrap();
        let mut d = Data::default();
        d.starts.push(Start { token: "batch".into(), policy: Policy::Mutants, count: 2, holder: Some(me), at: now() });
        d.starts.push(Start { token: "agent".into(), policy: Policy::Agent, count: 1, holder: Some(me), at: now() });
        let first = d.draw("batch", me).unwrap();
        assert_eq!(d.in_flight(), 3);
        assert_eq!(d.end_starts(now_ms(), |s| s.token == first), 1);
        d.draw("batch", me).unwrap();
        assert_eq!(d.draw("batch", me).unwrap_err(), "mutants batch batch has started every sandbox it counted");
        assert!(d.draw("agent", me).unwrap_err().contains("no mutants batch agent"));
        assert_eq!(d.in_flight(), 2);
    }

    #[test]
    fn live_holders_keep_their_claims_and_waits_past_the_stale_time() {
        let me = Holder::me().unwrap();
        let t = now();
        let old = t - STALE_SECS - 60;
        let mut d = Data::default();
        let mut stopping = Member::pending("a".into(), cargo(1), me, None);
        stopping.id = Some("bx_1".into());
        stopping.status = Status::Stopping;
        stopping.since = old;
        let mut creating = Member::pending("b".into(), cargo(2), me, None);
        creating.since = old;
        d.members.insert("bx_1".into(), stopping);
        d.members.insert("pending-b".into(), creating);
        d.waiters.push(Waiter { policy: Policy::Agent, holder: me, at: old });
        d.starts.push(Start { token: "t".into(), policy: Policy::Agent, count: 1, holder: Some(me), at: old });
        d.settle(t);
        assert_eq!(d.members["bx_1"].status, Status::Stopping);
        assert!(d.members.contains_key("pending-b"));
        assert!(d.interactive_waiting());
        assert!(d.starts.is_empty());
    }

    #[test]
    fn a_claim_changes_nothing_once_another_process_holds_the_member() {
        let (store, base) = store();
        let me = Holder::me().unwrap();
        let other = Holder::of(std::os::unix::process::parent_id()).unwrap();
        store
            .with(|d| {
                let mut m = Member::pending("pool-cargo-acme--widgets-01".into(), cargo(1), other, None);
                m.id = Some("bx_1".into());
                m.status = Status::Stopping;
                d.members.insert("bx_1".into(), m);
                d.members.insert("pending-x".into(), Member::pending("x".into(), cargo(2), other, None));
            })
            .unwrap();
        let claim = Claim::new(&store, "bx_1".into(), me);
        assert!(!claim.held());
        assert!(claim.finish(Member::free).is_err());
        drop(Claim::new(&store, "bx_1".into(), me));
        assert!(Claim::new(&store, "pending-x".into(), me).set_id("bx_2").is_err());
        drop(Claim::new(&store, "pending-x".into(), me));
        assert!(Claim::new(&store, "bx_1".into(), me).forget().is_ok());
        let data = store.read().unwrap();
        assert_eq!(data.members["bx_1"].status, Status::Stopping);
        assert_eq!(data.members["bx_1"].holder, Some(other));
        assert!(data.members.contains_key("pending-x"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_malformed_file_is_reported_not_replaced() {
        let (store, base) = store();
        fs::write(store.file(), "{\"version\":1,\"members\":{\"bx_1\":{}},\"starts\":[],\"waiters\":[]}").unwrap();
        let err = store.with(|_| ()).unwrap_err();
        assert!(err.contains("member bx_1 is malformed") && err.contains("move it aside"), "{err}");
        assert!(fs::read_to_string(store.file()).unwrap().contains("bx_1"));
        let _ = fs::remove_dir_all(base);
    }
}
