//! The real boat CLI, called by absolute path with a time limit, and the parts of its JSON the
//! pool reads.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::time::parse_rfc3339;

/// Time limits on boat calls, as cargo-lane gave them.
pub mod limit {
    use std::time::Duration;

    /// `list`, `limits` and `info`.
    pub const READ: Duration = Duration::from_secs(20);
    /// `delete` and `extend`.
    pub const CHANGE: Duration = Duration::from_secs(60);
    /// `stop`.
    pub const STOP: Duration = Duration::from_secs(300);
    /// `new` and `resume`.
    pub const START: Duration = Duration::from_secs(600);
}

/// What one boat call left: whether it exited 0, and its stdout and stderr together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// It exited 0.
    pub ok: bool,
    /// Its stdout, then its stderr.
    pub text: String,
}

/// Something that runs boat.
pub trait Boat {
    /// Runs boat with `args`, stopping it after `limit`.
    fn call(&self, args: &[&str], limit: Duration) -> Answer;
}

/// The real boat CLI at an absolute path, run with the pool's own boat config.
#[derive(Debug, Clone)]
pub struct Cli {
    /// The CLI.
    pub path: PathBuf,
    /// `pool.boat_config_home`: the `XDG_CONFIG_HOME` every pool call runs with.
    pub config_home: Option<PathBuf>,
}

impl Cli {
    /// The CLI at `path`, run with `config_home` as `XDG_CONFIG_HOME` when it is set.
    ///
    /// # Errors
    ///
    /// When `config_home` is not a directory this user owns that no other user can write.
    pub fn new(path: PathBuf, config_home: Option<PathBuf>) -> Result<Self, String> {
        if let Some(dir) = &config_home {
            private_dir(dir)?;
        }
        Ok(Self { path, config_home })
    }

    /// A command that runs the CLI as the pool does: with the pool's boat config, and no update of
    /// the CLI in the middle of a pool call.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.path);
        cmd.env("BOAT_NO_UPDATE", "1");
        if let Some(dir) = &self.config_home {
            cmd.env("XDG_CONFIG_HOME", dir);
        }
        cmd
    }
}

/// Checks that `dir` is a directory this user owns and no other user can write, so nobody else can
/// change the boat config the pool's calls read.
///
/// # Errors
///
/// What is wrong with it.
pub fn private_dir(dir: &Path) -> Result<(), String> {
    let shown = dir.display();
    let meta = fs::metadata(dir).map_err(|err| format!("pool.boat_config_home {shown} cannot be read: {err}"))?;
    if !meta.is_dir() {
        return Err(format!("pool.boat_config_home {shown} is not a directory"));
    }
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(format!("pool.boat_config_home {shown} is not owned by this user, or others can write it"));
    }
    Ok(())
}

impl Boat for Cli {
    fn call(&self, args: &[&str], limit: Duration) -> Answer {
        let child =
            self.command().args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(err) => return Answer { ok: false, text: format!("cannot run {}: {err}", self.path.display()) },
        };
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            thread::spawn(move || {
                let mut out = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut out);
                }
                out
            })
        };
        let stdout = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let stderr = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + limit;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let mut text = String::from_utf8_lossy(&stdout.join().unwrap_or_default()).into_owned();
        text.push_str(&String::from_utf8_lossy(&stderr.join().unwrap_or_default()));
        if status.is_none() {
            text.push_str(&format!(
                "\nboat {} did not finish within {} s",
                args.first().unwrap_or(&""),
                limit.as_secs()
            ));
        }
        Answer { ok: status.is_some_and(|s| s.success()), text }
    }
}

/// The symbolic link, relative to the home directory, to the real boat CLI install last found, so
/// every caller runs that one whatever its `PATH`, systemd user services included.
pub const RECORDED: &str = ".local/opt/drawbar/real-boat";
/// How many links the kernel follows before it gives up on a path.
const MAX_LINKS: usize = 40;
/// The `PATH` the reaper's service runs with, `~/.local/bin` left out.
pub const SERVICE_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// The real boat CLI: `configured` when the config names one, else the one install recorded in
/// [`RECORDED`], else the first `boat` on `path` outside `~/.local/bin` that is not this binary.
///
/// # Errors
///
/// Why none was found.
pub fn locate(configured: Option<&Path>, path: Option<OsString>, home: Option<&Path>) -> Result<PathBuf, String> {
    choose(configured, || recorded(home).or_else(|| on_path(path, home)))
}

/// The real boat CLI install records: as [`locate`], but a `boat` on `path` comes before the one an
/// earlier install recorded.
///
/// # Errors
///
/// Why none was found.
pub fn discover(configured: Option<&Path>, path: Option<OsString>, home: Option<&Path>) -> Result<PathBuf, String> {
    choose(configured, || on_path(path, home).or_else(|| recorded(home)))
}

fn choose(configured: Option<&Path>, found: impl FnOnce() -> Option<PathBuf>) -> Result<PathBuf, String> {
    match configured {
        Some(boat) if usable(boat) => Ok(boat.to_owned()),
        Some(boat) if executable(boat) => {
            Err(format!("pool.boat is {}, which is drawbar's boat shim, not the real boat CLI", boat.display()))
        }
        Some(boat) => Err(format!("pool.boat is {}, which is not an executable file", boat.display())),
        None => {
            found().ok_or_else(|| "no boat CLI on PATH outside ~/.local/bin; set pool.boat in the config".to_owned())
        }
    }
}

fn recorded(home: Option<&Path>) -> Option<PathBuf> {
    fs::read_link(home?.join(RECORDED)).ok().filter(|boat| usable(boat))
}

fn on_path(path: Option<OsString>, home: Option<&Path>) -> Option<PathBuf> {
    let skip = home.and_then(|h| identity(&h.join(".local/bin")));
    env::split_paths(&path?)
        .filter(|dir| dir.is_absolute() && (skip.is_none() || identity(dir) != skip))
        .map(|dir| dir.join("boat"))
        .find(|boat| usable(boat))
}

fn usable(boat: &Path) -> bool {
    executable(boat) && identity(boat) != env::current_exe().ok().and_then(|me| identity(&me))
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Whether running `boat` runs `slot`, the path of the shim's link, at `boat` itself or at a link
/// on the way to its file, so putting the shim at `slot` would make `boat` the shim.
#[must_use]
pub fn runs_through(boat: &Path, slot: &Path) -> bool {
    let place = |path: &Path| Some((identity(path.parent()?)?, path.file_name()?.to_owned()));
    let slot = place(slot);
    let mut path = boat.to_owned();
    for _ in 0..MAX_LINKS {
        if slot.is_some() && place(&path) == slot {
            return true;
        }
        let Ok(target) = fs::read_link(&path) else { return false };
        path = path.parent().unwrap_or(Path::new("/")).join(target);
    }
    false
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
}

/// Every JSON object in `text`, in order, wherever it starts: boat prints JSON lines, and may mix
/// them with plain warnings.
#[must_use]
pub fn objects(text: &str) -> Vec<serde_json::Map<String, Value>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find('{').map(|i| from + i) {
        let mut stream = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(Value::Object(map))) => {
                from = at + stream.byte_offset();
                out.push(map);
            }
            _ => from = at + 1,
        }
    }
    out
}

/// The last error boat reported in `text`: its `code` and `error`, else the last non-empty line.
#[must_use]
pub fn last_error(text: &str) -> String {
    for object in objects(text).iter().rev() {
        if let Some(error) = object.get("error").filter(|e| !e.is_null()) {
            let code = object.get("code").and_then(Value::as_str).unwrap_or("");
            let error = error.as_str().map_or_else(|| error.to_string(), str::to_owned);
            return format!("{code} {error}").trim().to_owned();
        }
    }
    text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output").to_owned()
}

/// Errors that mean boat cannot start a sandbox now, not that the sandbox is bad.
#[must_use]
pub fn soft_error(text: &str) -> bool {
    ["rate_limited", "limit_reached", "no_ready_machine", "startWindowFull", "start window"]
        .iter()
        .any(|e| text.contains(e))
}

/// How a sandbox's state reads to the pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Up and usable: `ready`, `idle` or `running`.
    Running,
    /// Down, with its disk kept: `stopped` or `archived`.
    Stopped,
    /// On its way somewhere: anything else.
    Busy,
}

impl Kind {
    /// The kind of boat state `state`.
    #[must_use]
    pub fn of(state: &str) -> Self {
        match state {
            "ready" | "idle" | "running" => Self::Running,
            "stopped" | "archived" => Self::Stopped,
            _ => Self::Busy,
        }
    }
}

/// One sandbox as `boat list` or `boat info` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// Its id.
    pub id: String,
    /// Its name, empty when it has none.
    pub name: String,
    /// Its state.
    pub state: String,
    /// Whether its disk has finished hydrating.
    pub hydrated: Option<bool>,
    /// When it was created.
    pub created: Option<u64>,
    /// When it last stopped.
    pub stopped: Option<u64>,
    /// When its auto-stop last reset: `archiveAfter` less `ttlSeconds`.
    pub touched: Option<u64>,
}

impl Sandbox {
    /// From one entry of `boat list` or the `sandbox` of `boat info`.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str().filter(|s| !s.is_empty())?.to_owned();
        let state = value.get("state")?.as_str().filter(|s| !s.is_empty())?.to_owned();
        let stamp = |key| value.get(key).and_then(Value::as_str).and_then(parse_rfc3339);
        let ttl = value.get("ttlSeconds").and_then(Value::as_f64).filter(|t| t.is_finite() && *t >= 0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let touched = stamp("archiveAfter").zip(ttl).map(|(at, ttl)| at.saturating_sub(ttl as u64));
        Some(Self {
            id,
            name: value.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
            state,
            hydrated: value.get("hydrated").and_then(Value::as_bool),
            created: stamp("createdAt"),
            stopped: stamp("stoppedAt"),
            touched,
        })
    }

    /// How its state reads to the pool.
    #[must_use]
    pub fn kind(&self) -> Kind {
        Kind::of(&self.state)
    }
}

/// `boat list --all --json`, by id.
///
/// # Errors
///
/// When boat fails, answers with JSON the pool cannot read, or returns only its first page.
pub fn list(boat: &dyn Boat) -> Result<BTreeMap<String, Sandbox>, String> {
    let answer = boat.call(&["list", "--all", "--json"], limit::READ);
    if !answer.ok {
        return Err(format!("boat list failed: {}", last_error(&answer.text)));
    }
    let page = objects(&answer.text)
        .into_iter()
        .rev()
        .find(|o| o.contains_key("sandboxes"))
        .ok_or("boat list returned JSON the pool cannot read")?;
    if page.get("pageInfo").and_then(|p| p.get("hasMore")).and_then(Value::as_bool) == Some(true) {
        return Err("boat list returned only its first page".to_owned());
    }
    let entries =
        page.get("sandboxes").and_then(Value::as_array).ok_or("boat list returned JSON the pool cannot read")?;
    entries
        .iter()
        .map(|entry| {
            Sandbox::from_json(entry)
                .map(|s| (s.id.clone(), s))
                .ok_or_else(|| "boat list returned a sandbox with no id or state".to_owned())
        })
        .collect()
}

/// `boat info <id> --json`, or `None` when boat fails or names another sandbox.
#[must_use]
pub fn info(boat: &dyn Boat, id: &str) -> Option<Sandbox> {
    let answer = boat.call(&["info", id, "--json"], limit::READ);
    if !answer.ok {
        return None;
    }
    objects(&answer.text)
        .iter()
        .rev()
        .find_map(|o| o.get("sandbox").and_then(Sandbox::from_json))
        .filter(|s| s.id == id)
}

/// `boat info <reference> --json` for a sandbox named by its id or its name, or `None` when boat
/// fails or answers about another sandbox.
#[must_use]
pub fn info_named(boat: &dyn Boat, reference: &str) -> Option<Sandbox> {
    let answer = boat.call(&["info", reference, "--json"], limit::READ);
    if !answer.ok {
        return None;
    }
    objects(&answer.text)
        .iter()
        .rev()
        .find_map(|o| o.get("sandbox").and_then(Sandbox::from_json))
        .filter(|s| s.id == reference || s.name == reference)
}

/// The parts of `boat limits --json` the start budget reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    /// `canStart`.
    pub can_start: Option<bool>,
    /// `startWindowFull.freesAt`, or `later` when the window is full and names no time.
    pub window_full: Option<String>,
    /// `starts.day.used`.
    pub day_used: Option<u64>,
    /// `starts.day.remaining`.
    pub day_remaining: Option<u64>,
    /// `starts.hour.remaining`.
    pub hour_remaining: Option<u64>,
    /// `starts.minute.remaining`.
    pub minute_remaining: Option<u64>,
    /// `planIncluded.vmHoursRemaining`.
    pub plan_hours: Option<f64>,
}

impl Limits {
    /// From the object `boat limits --json` prints.
    #[must_use]
    pub fn from_json(value: &Value) -> Self {
        let at = |path: &[&str]| path.iter().try_fold(value, |v, key| v.get(key));
        let count = |path: &[&str]| at(path).and_then(Value::as_u64);
        let window_full = at(&["startWindowFull"])
            .filter(|w| !w.is_null() && *w != &Value::Bool(false))
            .map(|w| w.get("freesAt").and_then(Value::as_str).unwrap_or("later").to_owned());
        Self {
            can_start: at(&["canStart"]).and_then(Value::as_bool),
            window_full,
            day_used: count(&["starts", "day", "used"]),
            day_remaining: count(&["starts", "day", "remaining"]),
            hour_remaining: count(&["starts", "hour", "remaining"]),
            minute_remaining: count(&["starts", "minute", "remaining"]),
            plan_hours: at(&["planIncluded", "vmHoursRemaining"]).and_then(Value::as_f64),
        }
    }
}

/// `boat limits --json`.
///
/// # Errors
///
/// When boat fails or answers with no JSON object.
pub fn limits(boat: &dyn Boat) -> Result<Limits, String> {
    let answer = boat.call(&["limits", "--json"], limit::READ);
    if !answer.ok {
        return Err(format!("boat limits failed: {}", last_error(&answer.text)));
    }
    objects(&answer.text)
        .pop()
        .map(|o| Limits::from_json(&Value::Object(o)))
        .ok_or_else(|| "boat limits returned no JSON".to_owned())
}

/// The id in a `boat new --json` answer's `ready` event, when there is one.
#[must_use]
pub fn ready_id(text: &str) -> Option<String> {
    objects(text)
        .iter()
        .find(|o| o.get("event").and_then(Value::as_str) == Some("ready"))
        .and_then(|o| o.get("id").and_then(Value::as_str))
        .map(str::to_owned)
}

/// The first id a `boat new --json` answer names, ready or not, so a failed create can be cleaned up.
#[must_use]
pub fn any_id(text: &str) -> Option<String> {
    objects(text).iter().find_map(|o| o.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_json_objects_among_warnings() {
        let text = "warning: a newer boat CLI is available\n{\"event\":\"created\",\"id\":\"bx_1\"}\nnoise { not json\n{\"event\":\"ready\",\"id\":\"bx_1\"}\n";
        let found = objects(text);
        assert_eq!(found.len(), 2);
        assert_eq!(ready_id(text).as_deref(), Some("bx_1"));
        assert_eq!(any_id("{\"event\":\"created\",\"id\":\"bx_2\"}\n{\"error\":\"timeout\"}").as_deref(), Some("bx_2"));
        assert_eq!(ready_id("{\"event\":\"created\",\"id\":\"bx_2\"}"), None);
    }

    #[test]
    fn last_error_prefers_boat_errors_over_lines() {
        assert_eq!(last_error("{\"code\":\"limit_reached\",\"error\":\"no starts\"}\nbye"), "limit_reached no starts");
        assert_eq!(last_error("{\"error\":\"snapshot_data_expired\"}"), "snapshot_data_expired");
        assert_eq!(last_error("first\n\nsecond\n  \n"), "second");
        assert_eq!(last_error(""), "no output");
        assert!(soft_error("{\"error\":\"rate_limited\"}"));
        assert!(!soft_error("{\"error\":\"snapshot_data_expired\"}"));
    }

    #[test]
    fn reads_sandboxes_and_their_times() {
        let s = Sandbox::from_json(&json!({
            "id": "bx_1", "name": "pool-cargo-widgets-01", "state": "stopped", "hydrated": true,
            "createdAt": "2026-12-04T10:00:00Z", "stoppedAt": "2026-12-04T11:00:00Z",
            "archiveAfter": "2026-12-04T12:00:00Z", "ttlSeconds": 7200
        }))
        .unwrap();
        assert_eq!(s.kind(), Kind::Stopped);
        assert_eq!(s.created, Some(1_796_378_400));
        assert_eq!(s.stopped, Some(1_796_382_000));
        assert_eq!(s.touched, Some(1_796_378_400));
        assert!(Sandbox::from_json(&json!({"id": "bx_1"})).is_none());
        assert!(Sandbox::from_json(&json!({"id": "", "state": "running"})).is_none());
        assert_eq!(Kind::of("ready"), Kind::Running);
        assert_eq!(Kind::of("archived"), Kind::Stopped);
        assert_eq!(Kind::of("stopping"), Kind::Busy);
    }

    #[test]
    fn reads_the_limits_the_budget_needs() {
        let lim = Limits::from_json(&json!({
            "canStart": true, "startWindowFull": null, "planIncluded": {"vmHoursRemaining": 412.5},
            "starts": {"day": {"used": 40, "remaining": 460}, "hour": {"remaining": 30}, "minute": {"remaining": 5}}
        }));
        assert_eq!(lim.can_start, Some(true));
        assert_eq!(lim.window_full, None);
        assert_eq!((lim.day_used, lim.day_remaining), (Some(40), Some(460)));
        assert_eq!((lim.hour_remaining, lim.minute_remaining), (Some(30), Some(5)));
        assert_eq!(lim.plan_hours, Some(412.5));
        let full = Limits::from_json(&json!({"startWindowFull": {"freesAt": "2026-12-04T22:56:19Z"}}));
        assert_eq!(full.window_full.as_deref(), Some("2026-12-04T22:56:19Z"));
        assert_eq!(full.day_remaining, None);
    }

    #[test]
    fn locate_skips_local_bin_and_this_binary() {
        let root = std::env::temp_dir().join(format!("drawbar-boat-locate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let local = root.join("home/.local/bin");
        let real = root.join("opt/bin");
        for dir in [&local, &real] {
            fs::create_dir_all(dir).unwrap();
            let boat = dir.join("boat");
            fs::write(&boat, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&boat, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        let path = env::join_paths([&local, &real]).unwrap();
        assert_eq!(locate(None, Some(path.clone()), Some(&root.join("home"))), Ok(real.join("boat")));
        assert_eq!(locate(None, Some(env::join_paths([&local]).unwrap()), Some(&root.join("home"))).ok(), None);
        assert_eq!(locate(Some(&real.join("boat")), None, None), Ok(real.join("boat")));
        assert!(locate(Some(&root.join("missing")), Some(path), None).unwrap_err().contains("pool.boat"));
        assert!(locate(Some(&env::current_exe().unwrap()), None, None).unwrap_err().contains("drawbar's boat shim"));
        let bare = env::join_paths([&local]).unwrap();
        fs::create_dir_all(root.join("home").join(RECORDED).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(real.join("boat"), root.join("home").join(RECORDED)).unwrap();
        assert_eq!(locate(None, Some(bare.clone()), Some(&root.join("home"))), Ok(real.join("boat")));
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        fs::copy(real.join("boat"), other.join("boat")).unwrap();
        let service = env::join_paths([&other]).unwrap();
        assert_eq!(locate(None, Some(service.clone()), Some(&root.join("home"))), Ok(real.join("boat")));
        assert_eq!(discover(None, Some(service), Some(&root.join("home"))), Ok(other.join("boat")));
        fs::remove_file(root.join("home").join(RECORDED)).unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("home").join(RECORDED)).unwrap();
        assert_eq!(locate(None, Some(bare), Some(&root.join("home"))).ok(), None);
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&local, &alias).unwrap();
        let slot = local.join("boat");
        let through = root.join("through");
        std::os::unix::fs::symlink("alias/boat", &through).unwrap();
        assert!([&slot, &alias.join("boat"), &through].iter().all(|boat| runs_through(boat, &slot)));
        fs::remove_file(&slot).unwrap();
        std::os::unix::fs::symlink(real.join("boat"), &slot).unwrap();
        assert!(runs_through(&through, &slot) && !runs_through(&real.join("boat"), &slot));
        let dotted = root.join("home/.local/share/../bin");
        fs::create_dir_all(root.join("home/.local/share")).unwrap();
        for first in [alias, dotted] {
            let path = env::join_paths([&first, &real]).unwrap();
            assert_eq!(
                locate(None, Some(path), Some(&root.join("home"))),
                Ok(real.join("boat")),
                "{}",
                first.display()
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}
