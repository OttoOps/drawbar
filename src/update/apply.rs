//! A plain `drawbar update`: refuse what cannot be done safely, take the update lock, finish an
//! interrupted update, then download, verify and install the release through the new binary's own
//! `drawbar install --refresh-units`, and end with `drawbar doctor`. ADR 0018, items 3 to 11.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use rustix::fs::{Access, FlockOperation, flock};
use rustix::io::{Errno, FdFlags};
use sha2::{Digest, Sha256};

use super::child::{Failed, Runner};
use super::{FAILED, REPO, Release, Stop, Version, cache, resolve};
use crate::install::{self, DRAWBARD, Layout};

/// The lock file in the install directory that one update at a time holds.
pub const LOCK: &str = install::UPDATE_LOCK;
/// The marker in the install directory that an update writes before its swap and removes once its
/// units are reloaded.
pub const PENDING: &str = install::UPDATE_PENDING;
/// The environment variable naming the `gh` program, `gh` when unset or empty.
pub const GH_ENV: &str = "DRAWBAR_GH";
/// What `drawbar install --help` says in a release that can run as the `boat` shim, which an update
/// needs while `~/.local/bin/boat` links to drawbar (ADR 0041).
pub const BOAT_SHIM_HELP: &str = "~/.local/bin/boat";
pub(super) const AGENT_HELP: &str = "drawbar agents enable";

/// The first release whose `drawbar install` has `--refresh-units`, so the oldest `--version`
/// update can install.
pub const REFRESH_FLOOR: Version = Version { major: 0, minor: 7, patch: 0 };
/// The first release whose cargo lane reads its settings from drawbar's config, where install
/// moves cargo-lane's old config, so the oldest `--version` update can install while the lane is
/// installed: an older binary run as `cargo` would take the call for one of its own commands, or
/// run the lane on its defaults (ADR 0041).
pub const LANE_FLOOR: Version = Version { major: 0, minor: 31, patch: 0 };
/// What `drawbar install --help` says in a release that carries the cargo lane.
pub const LANE_HELP: &str = "~/.local/bin/cargo";
/// What `drawbar install --help` says in a release that puts back a cargo lane drawbar took over
/// from `contrib/cargo-lane/install.sh`.
pub const TAKEOVER_HELP: &str = "units it replaces for uninstall to put back";
/// The first gh with `gh attestation`.
pub const GH_MINIMUM: (u64, u64) = (2, 49);
const PENDING_HEADER: &str = "drawbar-update 1";

/// What an update in progress records before its swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    /// The version being installed.
    pub version: Version,
    /// Whether `drawbard.service` was active before the swap.
    pub drawbard_active: bool,
}

impl Pending {
    /// The marker file's contents.
    #[must_use]
    pub fn render(self) -> String {
        let state = if self.drawbard_active { "active" } else { "inactive" };
        format!("{PENDING_HEADER}\nversion {}\ndrawbard {state}\n", self.version)
    }

    /// Parses a marker file's contents.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        (lines.next()? == PENDING_HEADER).then_some(())?;
        let version = Version::parse(lines.next()?.strip_prefix("version ")?)?;
        let drawbard_active = match lines.next()?.strip_prefix("drawbard ")? {
            "active" => true,
            "inactive" => false,
            _ => return None,
        };
        lines.next().is_none().then_some(Self { version, drawbard_active })
    }
}

/// The checks before anything is locked or downloaded: the running binary is the installed copy,
/// the install directories are writable, and a `--version` release is one update can install.
///
/// # Errors
///
/// The one line that says why update cannot run, and what to run instead.
pub fn preflight(layout: &Layout, exe: &Path, version: Option<Version>, running: Version) -> Result<(), String> {
    installed_check(layout, exe, running_image(exe).ok())?;
    writable_and_floor(layout, version, running)
}

fn installed_check(layout: &Layout, exe: &Path, image: Option<fs::Metadata>) -> Result<(), String> {
    let installed =
        image.zip(fs::metadata(&layout.binary).ok()).is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino());
    if !installed {
        return Err(format!(
            "this drawbar is {}, not the installed copy {}; run `drawbar install` from this build, or \
             deploy/install.sh, instead",
            exe.display(),
            layout.binary.display()
        ));
    }
    Ok(())
}

/// [`preflight`] for a running image given as `image`, the file at that path.
///
/// # Errors
///
/// As [`preflight`].
pub fn preflight_as(layout: &Layout, image: &Path, version: Option<Version>, running: Version) -> Result<(), String> {
    installed_check(layout, image, fs::metadata(image).ok())?;
    writable_and_floor(layout, version, running)
}

fn writable_and_floor(layout: &Layout, version: Option<Version>, running: Version) -> Result<(), String> {
    for dir in [&layout.opt, &layout.bin] {
        if rustix::fs::access(dir, Access::WRITE_OK).is_err() {
            return Err(format!("{} is not writable, so drawbar update cannot install there", dir.display()));
        }
    }
    if let Some(version) = version.filter(|&v| v < REFRESH_FLOOR && v != running) {
        return Err(format!(
            "drawbar update installs {} or later; run deploy/install.sh --version {} for {}",
            REFRESH_FLOOR.tag(),
            version.tag(),
            version.tag()
        ));
    }
    if let Some(version) = version.filter(|&v| v < LANE_FLOOR && v != running) {
        if install::lane_installed(layout) {
            return Err(lane_refusal(layout, version, &lane_role(layout)));
        }
    }
    Ok(())
}

/// What a release older than [`LANE_FLOOR`] cannot do while the cargo lane is installed.
fn lane_role(layout: &Layout) -> String {
    format!("run as the cargo lane that {} is", layout.bin.join("cargo").display())
}

/// Why update refuses `release` while the cargo lane is installed: it cannot do `what` for it.
fn lane_refusal(layout: &Layout, release: Version, what: &str) -> String {
    let config = layout
        .config
        .file
        .as_deref()
        .map_or_else(|| "~/.config/drawbar/config.toml".to_owned(), |file| file.display().to_string());
    format!(
        "drawbar {release} cannot {what}; set enabled = false under [lane] in {config} and run `drawbar install` \
         first, nothing was changed"
    )
}

/// The file this process executes: on Linux `/proc/self/exe`, which stays that file even after
/// another install renames a new copy over its path, so a stale copy never passes for the installed
/// one; elsewhere the file at `exe`.
fn running_image(exe: &Path) -> io::Result<fs::Metadata> {
    if cfg!(target_os = "linux") { fs::metadata("/proc/self/exe") } else { fs::metadata(exe) }
}

/// Checks, under the update lock, that the installed copy is still the file `seen` identified
/// before the lock and still reports the running version, so an update whose copy another install
/// replaced never acts on its old version. This holds where the running image cannot be told apart
/// from the file at its path, as on macOS.
///
/// # Errors
///
/// When the copy was replaced or reports another version, or a signal stopped the check.
pub fn still_installed(
    layout: &Layout,
    runner: &Runner,
    seen: Option<(u64, u64)>,
    running: Version,
) -> Result<(), Stop> {
    let replaced = || {
        Stop::Error(format!(
            "another install replaced {} while this drawbar {running} waited; run drawbar update again",
            layout.binary.display()
        ))
    };
    if seen.is_none() || file_id(&layout.binary) != seen {
        return Err(replaced());
    }
    let mut cmd = Command::new(&layout.binary);
    cmd.arg("--version").stdin(Stdio::null());
    let out = runner.output(&mut cmd).map_err(|failed| match failed {
        Failed::Signal(signo) => Stop::Signal(signo),
        Failed::Spawn(err) => Stop::Error(format!("cannot run {}: {err}", layout.binary.display())),
    })?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim_end() != format!("drawbar {running}") {
        return Err(replaced());
    }
    Ok(())
}

/// The device and inode of the file at `path`.
#[must_use]
pub fn file_id(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
}

/// Takes the update lock without waiting.
///
/// # Errors
///
/// When another update holds it, or it cannot be opened.
pub fn lock(layout: &Layout) -> Result<File, String> {
    let path = layout.opt.join(LOCK);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    match flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {
            let mut held = &file;
            held.set_len(0)
                .and_then(|()| held.write_all(format!("{}\n", std::process::id()).as_bytes()))
                .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
            Ok(file)
        }
        Err(Errno::WOULDBLOCK) => {
            Err(format!("another drawbar update is running (it holds {}); let it finish", path.display()))
        }
        Err(err) => Err(format!("cannot lock {}: {}", path.display(), io::Error::from(err))),
    }
}

/// Reads the pending marker.
///
/// # Errors
///
/// When it exists but cannot be read or parsed.
pub fn read_pending(layout: &Layout) -> Result<Option<Pending>, String> {
    let path = layout.opt.join(PENDING);
    match fs::read_to_string(&path) {
        Ok(text) => Pending::parse(&text)
            .map(Some)
            .ok_or_else(|| format!("{} is not a drawbar update marker; remove it and run again", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("cannot read {}: {err}", path.display())),
    }
}

fn remove_pending(layout: &Layout) -> Result<(), String> {
    let path = layout.opt.join(PENDING);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("cannot remove {}: {err}", path.display())),
    }
}

fn write_pending(layout: &Layout, pending: Pending) -> Result<(), String> {
    let path = layout.opt.join(PENDING);
    let tmp = layout.opt.join(format!(".{PENDING}.tmp-{}", std::process::id()));
    let result = fs::write(&tmp, pending.render()).and_then(|()| fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|err| format!("cannot write {}: {err}", path.display()))
}

/// A scratch directory under drawbar's cache directory, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn create(env: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let parent = cache::dir(env).ok_or("neither XDG_CACHE_HOME nor HOME is an absolute path")?;
        cache::private(&parent)?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let dir = parent.join(format!("update-{}-{nanos}", std::process::id()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(err) = remove_tree(&self.0) {
            eprintln!("drawbar: cannot remove {}: {err}; remove it by hand", self.0.display());
        }
    }
}

/// Removes the directory tree at `dir`, first making each directory in it, never a link's target,
/// writable by its owner, since a release archive can unpack read-only directories.
///
/// # Errors
///
/// When the tree cannot be removed.
pub fn remove_tree(dir: &Path) -> io::Result<()> {
    fn writable(dir: &Path) {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                writable(&entry.path());
            }
        }
    }
    match fs::symlink_metadata(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_dir() => writable(dir),
        _ => {}
    }
    fs::remove_dir_all(dir)
}

/// What `update --json` reports, kept up to date while the update runs.
pub struct Outcome {
    pub(super) installed: Option<Version>,
    status: &'static str,
    /// The code for what stops the update if it stops now.
    pub(super) stopped_by: Cow<'static, str>,
    attested: bool,
}

impl Default for Outcome {
    fn default() -> Self {
        Self { installed: None, status: "blocked", stopped_by: "preflight".into(), attested: false }
    }
}

impl Outcome {
    pub(super) fn json(&self, target: Option<Version>) -> serde_json::Value {
        let mut out = serde_json::json!({
            "schema": 1, "operation": "update", "status": self.status,
            "target": target.map(|v| v.to_string()),
            "installedVersion": self.installed.map(|v| v.to_string()),
            "attestationVerified": self.attested,
        });
        if !matches!(self.status, "installed" | "unchanged") {
            out["reason"] = self.stopped_by.as_ref().into();
        }
        out
    }
}

/// One update run: the options, what it reports, the install layout, the running binary, the
/// children's runner and the lock.
pub struct Update<'a> {
    pub options: &'a super::Options,
    pub outcome: &'a mut Outcome,
    pub layout: Layout,
    pub exe: PathBuf,
    pub runner: Runner,
    pub lock: File,
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
}

impl Update<'_> {
    fn checkpoint(&self) -> Result<(), Stop> {
        self.runner.signal().map_or(Ok(()), |signo| Err(Stop::Signal(signo)))
    }

    fn output(&self, cmd: &mut Command, what: &str) -> Result<std::process::Output, Stop> {
        self.runner.output(cmd.stdin(Stdio::null())).map_err(|failed| match failed {
            Failed::Signal(signo) => Stop::Signal(signo),
            Failed::Spawn(err) => Stop::Error(format!("cannot run {what}: {err}")),
        })
    }

    /// Runs a plain update after [`preflight`] and [`lock`]: finish an interrupted update, or
    /// install the release when it is an update, else refresh units that differ and report.
    ///
    /// # Errors
    ///
    /// Why the update stopped.
    pub fn run(&mut self, version: Option<Version>, running: Version) -> Result<ExitCode, Stop> {
        if self.options.json && self.layout.opt.join(PENDING).symlink_metadata().is_ok() {
            self.outcome.status = "pending";
            self.outcome.stopped_by = "unfinished-update".into();
            return Err(Stop::Error(format!(
                "an earlier update did not finish; run `{} update` to finish it",
                self.layout.binary.display()
            )));
        }
        if self.options.json {
            self.check_source(version, running)?;
        }
        if let Some(pending) = read_pending(&self.layout)? {
            if pending.version == running {
                return self.resume(pending);
            }
            remove_pending(&self.layout)?;
            println!("drawbar: removed the marker of an update to {} that never swapped", pending.version);
        }
        if self.options.json && version == Some(running) {
            println!("drawbar: up to date ({running})");
            self.outcome.status = "incomplete";
            self.outcome.stopped_by = "doctor-unfinished".into();
            return self.health(running, "unchanged");
        }
        self.outcome.stopped_by = "release-unavailable".into();
        self.checkpoint()?;
        let (base, target) = super::release_host(self.env)?;
        let release = resolve(&self.runner, &base, version, &target)?;
        if version.is_none() {
            if let Some(dir) = cache::dir(self.env) {
                let entry = cache::Entry { latest: release.version, checked: cache::now() };
                if let Err(err) = cache::write(&dir.join(cache::FILE), &base, &target, &entry) {
                    eprintln!("drawbar: {err}");
                }
            }
        }
        let wanted = match version {
            Some(_) => release.version != running,
            None => release.version > running,
        };
        if wanted {
            return self.install(&base, &release, running);
        }
        let stale = install::stale_units(&self.layout)?;
        if !stale.is_empty() {
            println!("drawbar: {} differ from this drawbar's; refreshing them", stale.join(" and "));
            write_pending(&self.layout, Pending { version: running, drawbard_active: self.drawbard_active()? })?;
            let status = self.swap(&self.exe, None).inspect_err(|_| {
                let _ = remove_pending(&self.layout);
            })?;
            if !status.success() {
                return Err(Stop::Error(format!(
                    "drawbar install --refresh-units failed ({status}); run `drawbar update` again to finish it"
                )));
            }
            remove_pending(&self.layout)?;
            self.checkpoint()?;
        }
        println!("drawbar: up to date ({running})");
        Ok(ExitCode::SUCCESS)
    }

    /// Refuses a downgrade, and an installed copy other than the one `--from-sha256` names.
    fn check_source(&mut self, version: Option<Version>, running: Version) -> Result<(), Stop> {
        if version.is_some_and(|version| version < running) {
            self.outcome.stopped_by = "downgrade".into();
            return Err("a managed update cannot downgrade drawbar; nothing was changed".into());
        }
        if let Some(expected) = &self.options.from_sha256 {
            if *expected != crate::operation::digest(&self.layout.binary)? {
                self.outcome.stopped_by = "digest-mismatch".into();
                return Err(
                    "the installed copy does not have the SHA-256 --from-sha256 names; nothing was changed".into()
                );
            }
        }
        Ok(())
    }

    fn install(&mut self, base: &str, release: &Release, running: Version) -> Result<ExitCode, Stop> {
        let scratch = Scratch::create(self.env)?;
        let archive = scratch.0.join(&release.archive);
        println!("drawbar: downloading {}", release.archive);
        super::download(&self.runner, base, &release.url(&release.archive), &archive).map_err(|err| match err {
            Stop::Error(message) => {
                Stop::Error(format!("cannot download {} from {}: {message}", release.archive, super::origin(base)))
            }
            stop @ Stop::Signal(_) => stop,
        })?;
        self.outcome.stopped_by = "checksum-mismatch".into();
        verify_sum(&archive, &release.sha256)?;
        println!("drawbar: {} matches SHA256SUMS", release.archive);
        self.outcome.stopped_by = "attestation-unavailable".into();
        self.provenance(&archive, release.version)?;
        self.outcome.attested = self.options.require_attestation;
        self.outcome.stopped_by = "release-unusable".into();
        let binary = self.unpack(&archive, &scratch.0, release)?;
        self.checkpoint()?;

        self.outcome.stopped_by = "refresh-refused".into();
        let plan = if self.options.json { Some(self.refresh_plan(&binary, release.version)?) } else { None };
        let before = file_id(&self.layout.binary);
        let pending = Pending { version: release.version, drawbard_active: self.drawbard_active()? };
        write_pending(&self.layout, pending)?;
        println!("drawbar: installing {}", release.version);
        let status = self.swap(&binary, plan.as_deref());
        if file_id(&self.layout.binary) != before {
            self.outcome.status = "pending";
            self.outcome.stopped_by = "refresh-incomplete".into();
            self.outcome.installed = Some(release.version);
        }
        let status = status.inspect_err(|_| {
            if file_id(&self.layout.binary) == before {
                let _ = remove_pending(&self.layout);
            }
        })?;
        drop(scratch);
        if !status.success() {
            if file_id(&self.layout.binary) == before {
                remove_pending(&self.layout)?;
                return Err(Stop::Error(format!(
                    "drawbar install from {} failed ({status}) before it replaced anything; nothing was changed",
                    release.version
                )));
            }
            return Err(Stop::Error(format!(
                "drawbar {} is installed, but its install stopped before it finished ({status}); run `drawbar \
                 update` to finish it",
                release.version
            )));
        }
        remove_pending(&self.layout)?;
        self.outcome.status = "incomplete";
        self.outcome.stopped_by = "doctor-unfinished".into();
        println!("drawbar: updated {running} -> {}", release.version);
        self.checkpoint()?;
        self.health(release.version, "installed")
    }

    /// Asks the verified `binary` how it would refresh this install, and returns that plan's ID. The
    /// plan has to be for the installed copy this update checked. A plan the binary refuses gives its
    /// own reason.
    fn refresh_plan(&mut self, binary: &Path, version: Version) -> Result<String, Stop> {
        let out = self
            .output(Command::new(binary).args(["install", "--refresh-units", "--plan", "--json"]), "the new drawbar")?;
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        let plan = serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap_or_default();
        let id = plan["id"].as_str().filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        let ours = out.status.success()
            && plan["schema"] == 1
            && plan["status"] == "planned"
            && plan["operation"] == "refresh"
            && plan["version"] == version.to_string();
        let Some(id) = id.filter(|_| ours) else {
            if let Some(reason) = plan["reason"].as_str().filter(|r| r.len() <= 64 && !r.contains(char::is_control)) {
                self.outcome.stopped_by = reason.to_owned().into();
            }
            return Err(Stop::Error(format!(
                "drawbar {version} cannot refresh this install as a managed update; nothing was changed"
            )));
        };
        if plan["installedSha256"] != crate::operation::digest(&self.layout.binary)? {
            self.outcome.stopped_by = "digest-mismatch".into();
            return Err("the installed copy changed during the update; nothing was changed".into());
        }
        Ok(id.to_owned())
    }

    /// Finishes an update whose marker names the running version: reruns this binary's install,
    /// restarts drawbard when it was active and is not now, and checks health, all offline.
    fn resume(&mut self, pending: Pending) -> Result<ExitCode, Stop> {
        println!("drawbar: finishing the update to {} that stopped before it was done", pending.version);
        let status = self.swap(&self.exe, None)?;
        if !status.success() {
            return Err(Stop::Error(format!(
                "drawbar install --refresh-units failed ({status}); run `drawbar update` again once it is fixed"
            )));
        }
        let drawbard_ours = install::unit_is_ours(&self.layout.units.join(DRAWBARD)).ok().flatten() == Some(true);
        let stopped = pending.drawbard_active && drawbard_ours && {
            let state = self.drawbard_state()?.ok_or_else(|| {
                Stop::Error(format!(
                    "the units are refreshed, but `systemctl --user is-active {DRAWBARD}` failed, so drawbard may \
                     still be stopped; run `drawbar update` again to finish"
                ))
            })?;
            !state
        };
        if stopped {
            match install::restart_hazard(&self.layout) {
                None => {
                    let out = self.output(
                        Command::new(&self.layout.systemctl).args(["--user", "restart", DRAWBARD]),
                        "systemctl",
                    )?;
                    if !out.status.success() {
                        return Err(Stop::Error(format!(
                            "`systemctl --user restart {DRAWBARD}` failed ({}); run `drawbar update` again once \
                             it is fixed",
                            out.status
                        )));
                    }
                    println!("drawbar: restarted {DRAWBARD}, which was running before the update");
                }
                Some(fix) => println!("drawbar: left {DRAWBARD} stopped; {fix}"),
            }
        }
        remove_pending(&self.layout)?;
        println!("drawbar: finished the update to {}", pending.version);
        self.checkpoint()?;
        self.health(pending.version, "installed")
    }

    /// Runs `binary install --refresh-units` in its own process group, holding the update lock for
    /// it and holding stopping signals until it exits.
    fn swap(&self, binary: &Path, plan: Option<&str>) -> Result<ExitStatus, Stop> {
        let fd = self.lock.as_fd();
        rustix::io::fcntl_setfd(fd, FdFlags::empty())
            .map_err(|err| format!("cannot pass the update lock to install: {}", io::Error::from(err)))?;
        let mut cmd = Command::new(binary);
        cmd.args(["install", "--refresh-units"])
            .env(install::UPDATE_LOCK_ENV, std::process::id().to_string())
            .stdin(Stdio::null());
        if let Some(id) = plan {
            cmd.args(["--apply-plan", id, "--json"]).stdout(Stdio::null());
        }
        let status = self.runner.install(&mut cmd);
        let _ = rustix::io::fcntl_setfd(fd, FdFlags::CLOEXEC);
        status.map_err(|failed| match failed {
            Failed::Signal(signo) => Stop::Signal(signo),
            Failed::Spawn(err) => Stop::Error(format!("cannot run {}: {err}", binary.display())),
        })
    }

    /// Whether drawbar's `drawbard.service` is active, `None` when `systemctl` cannot tell.
    fn drawbard_state(&self) -> Result<Option<bool>, Stop> {
        if install::unit_is_ours(&self.layout.units.join(DRAWBARD)).ok().flatten() != Some(true) {
            return Ok(Some(false));
        }
        let mut cmd = Command::new(&self.layout.systemctl);
        cmd.args(["--user", "is-active", "--quiet", DRAWBARD]);
        Ok(match self.output(&mut cmd, "systemctl")?.status.code() {
            Some(0) => Some(true),
            Some(3) => Some(false),
            _ => None,
        })
    }

    /// [`Update::drawbard_state`] before anything changes: an unknown state stops the update.
    fn drawbard_active(&self) -> Result<bool, Stop> {
        self.drawbard_state()?.ok_or_else(|| {
            Stop::Error(format!(
                "cannot tell whether {DRAWBARD} is running (`systemctl --user is-active` failed); nothing was changed"
            ))
        })
    }

    /// Checks the archive's build attestation with gh when gh holds github.com credentials, as
    /// ADR 0018 item 4 defines signed in and signed out.
    fn provenance(&mut self, archive: &Path, target: Version) -> Result<(), Stop> {
        let gh = (self.env)(GH_ENV).unwrap_or_else(|| OsString::from("gh"));
        let gh_cmd = || {
            let mut cmd = Command::new(&gh);
            cmd.env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1");
            cmd
        };
        let version = match self.runner.output(gh_cmd().arg("--version").stdin(Stdio::null())) {
            Err(Failed::Spawn(err)) if err.kind() == io::ErrorKind::NotFound => {
                if self.options.require_attestation {
                    return Err("gh is not installed, and --require-attestation needs it; nothing was changed".into());
                }
                println!("drawbar: gh is not installed, so the build attestation was not checked");
                return Ok(());
            }
            Err(Failed::Spawn(err)) => return Err(Stop::Error(format!("cannot run gh: {err}"))),
            Err(Failed::Signal(signo)) => return Err(Stop::Signal(signo)),
            Ok(out) => gh_version(&String::from_utf8_lossy(&out.stdout)),
        };
        if version.is_none_or(|v| v < GH_MINIMUM) {
            return Err(Stop::Error(format!(
                "gh is older than {}.{}, the first with `gh attestation`; upgrade gh, or take it off PATH, then run \
                 drawbar update again; nothing was changed",
                GH_MINIMUM.0, GH_MINIMUM.1
            )));
        }
        let token = self.output(gh_cmd().args(["auth", "token", "--hostname", "github.com"]), "gh")?;
        if !token.status.success() {
            if self.options.require_attestation {
                return Err(
                    "gh is not signed in to github.com, and --require-attestation needs it; run `gh auth login`; \
                            nothing was changed"
                        .into(),
                );
            }
            let env_token = ["GH_TOKEN", "GITHUB_TOKEN"].iter().any(|name| (self.env)(name).is_some());
            let config = self.output(gh_cmd().args(["config", "get", "-h", "github.com", "user"]), "gh")?;
            let no_account = config.status.code() == Some(1)
                && String::from_utf8_lossy(&config.stderr).contains("could not find key");
            if env_token || !no_account {
                return Err(Stop::Error(
                    "gh has a github.com account but cannot give its token; fix gh, or run `gh auth logout \
                     --hostname github.com`, then run drawbar update again; nothing was changed"
                        .to_owned(),
                ));
            }
            println!("drawbar: gh is not signed in to github.com, so the build attestation was not checked");
            return Ok(());
        }
        let mut verify = gh_cmd();
        verify.env("GH_HOST", "github.com").args(["attestation", "verify"]).arg(archive).args(["-R", REPO]);
        if self.options.require_attestation {
            verify.args([
                "--source-ref",
                &format!("refs/tags/{}", target.tag()),
                "--signer-workflow",
                &format!("{REPO}/.github/workflows/release.yml"),
            ]);
        }
        let out = self.output(&mut verify, "gh")?;
        if !out.status.success() {
            self.outcome.stopped_by = "attestation-rejected".into();
            return Err(Stop::Error(format!(
                "`gh attestation verify` rejected {} ({}); nothing was changed",
                archive.file_name().unwrap_or_default().to_string_lossy(),
                out.status
            )));
        }
        println!("drawbar: verified the build attestation with gh");
        Ok(())
    }

    /// Unpacks the archive and checks that its binary runs here, reports the release's version, and
    /// has `install --refresh-units`. Returns the binary's path.
    fn unpack(&self, archive: &Path, scratch: &Path, release: &Release) -> Result<PathBuf, Stop> {
        let dest = scratch.join("unpacked");
        fs::create_dir(&dest).map_err(|err| format!("cannot create {}: {err}", dest.display()))?;
        let mut tar = Command::new("tar");
        tar.arg("-xzf").arg(archive).arg("-C").arg(&dest);
        let out = self.output(&mut tar, "tar")?;
        if !out.status.success() {
            return Err(Stop::Error(format!(
                "tar cannot unpack {} ({}); nothing was changed",
                release.archive, out.status
            )));
        }
        let stem = release.archive.strip_suffix(".tar.gz").unwrap_or(&release.archive);
        let binary = dest.join(stem).join("drawbar");
        if !binary.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err(Stop::Error(format!("{} holds no {stem}/drawbar; nothing was changed", release.archive)));
        }
        let want = format!("drawbar {}", release.version);
        let out = self.output(Command::new(&binary).arg("--version"), "the new drawbar")?;
        let got = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || got.trim_end() != want {
            return Err(Stop::Error(format!(
                "the new binary does not run here as {want} (it printed {:?}, {}); nothing was changed",
                printable(got.lines().next().unwrap_or("")),
                out.status
            )));
        }
        let out = self.output(Command::new(&binary).args(["install", "--help"]), "the new drawbar")?;
        let help = String::from_utf8_lossy(&out.stdout);
        if !help.contains("--refresh-units") {
            return Err(Stop::Error(format!(
                "drawbar {} cannot refresh units during an update; run deploy/install.sh --version {} for it",
                release.version,
                release.version.tag()
            )));
        }
        if !help.contains(AGENT_HELP)
            && !fs::symlink_metadata(self.layout.opt.join("boat-only"))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Err(Stop::Error(format!(
                "drawbar {} cannot preserve Boat-only agent routing. Kept the installed version",
                release.version
            )));
        }
        if install::lane_installed(&self.layout) && !help.contains(LANE_HELP) {
            return Err(Stop::Error(lane_refusal(&self.layout, release.version, &lane_role(&self.layout))));
        }
        if install::took_over(&self.layout) && !help.contains(TAKEOVER_HELP) {
            let what = "put back the cargo lane drawbar took over from contrib/cargo-lane/install.sh";
            return Err(Stop::Error(lane_refusal(&self.layout, release.version, what)));
        }
        let boat_shim = install::classify(&self.layout, install::BOAT).is_ok_and(|slot| slot == install::Slot::Ours);
        if boat_shim && !help.contains(BOAT_SHIM_HELP) {
            return Err(Stop::Error(format!(
                "drawbar {} cannot run as the boat shim that {} is; set pool.enabled = false in the drawbar config and \
                 run `drawbar install` first, nothing was changed",
                release.version,
                self.layout.bin.join(install::BOAT).display()
            )));
        }
        Ok(binary)
    }

    /// Runs the installed binary's `drawbar doctor` and prints its report. A failed check makes the
    /// update exit [`FAILED`] with a line naming doctor's fix; a warning does not, and leaves the
    /// status at `healthy`.
    fn health(&mut self, version: Version, healthy: &'static str) -> Result<ExitCode, Stop> {
        let out = self.output(Command::new(&self.layout.binary).arg("doctor"), "drawbar doctor")?;
        let report = String::from_utf8_lossy(&out.stdout);
        print!("{report}");
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        let finished = report.lines().any(|line| line.starts_with("healthy: ") || line.starts_with("unhealthy: "));
        if !finished || !matches!(out.status.code(), Some(0 | 1)) {
            eprintln!(
                "drawbar: drawbar {version} is installed, but drawbar doctor did not finish ({}); run `drawbar doctor`",
                out.status
            );
            return Ok(ExitCode::from(FAILED));
        }
        let failures = doctor_failures(&report);
        if failures.is_empty() {
            self.outcome.status = healthy;
            return Ok(ExitCode::SUCCESS);
        }
        self.outcome.status = "unhealthy";
        self.outcome.stopped_by = "doctor-failed".into();
        for (message, fix) in failures {
            eprintln!("drawbar: drawbar {version} is installed, but doctor reports: {message}; fix: {fix}");
        }
        Ok(ExitCode::from(FAILED))
    }
}

/// The `fail` checks in a `drawbar doctor` text report, each with its fix line.
#[must_use]
pub fn doctor_failures(report: &str) -> Vec<(String, String)> {
    let mut lines = report.lines().peekable();
    let mut out = Vec::new();
    while let Some(line) = lines.next() {
        let Some(message) = line.strip_prefix("fail ") else { continue };
        let fix = lines.peek().and_then(|next| next.trim_start().strip_prefix("fix: ")).unwrap_or("see the report");
        out.push((message.trim_start().to_owned(), fix.to_owned()));
    }
    out
}

/// The `major.minor` of `gh --version` output.
#[must_use]
pub fn gh_version(text: &str) -> Option<(u64, u64)> {
    let version = text.lines().next()?.strip_prefix("gh version ")?.split_whitespace().next()?;
    let mut parts = version.split(['.', '-']);
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn verify_sum(archive: &Path, want: &str) -> Result<(), String> {
    let fail = |err: io::Error| format!("cannot read {}: {err}", archive.display());
    let mut file = File::open(archive).map_err(fail)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        let n = file.read(&mut buf).map_err(fail)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        return Err(format!(
            "{} does not match its SHA-256 in SHA256SUMS; nothing was changed",
            archive.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    Ok(())
}

fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(80).collect()
}
