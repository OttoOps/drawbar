//! `drawbar install --plan --json` and `install --apply-plan ID --json` (ADR 0054). Both prepare the
//! install the way `drawbar install` does, then hash what they read and what they would do into the
//! plan's ID, so an apply goes ahead only while the reviewed state still holds.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rustix::fs::Mode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    ALL_UNITS, BOAT, ConfigStep, DRAWBARD, FAILED, LANE_DROP_IN, LANE_RETIRED, LANE_UNITS, LINKS, Layout, Options,
    Prepared, Slot, UPDATE_LOCK_ENV, apply_install, classify, env, hold_update_lock, prepare_install, unit_is_ours,
};
use crate::operation::{Refusal, Report, digest};
use crate::protocol::others_can_write;
use crate::worktree::trust;

const UNSUPPORTED: &str = "unsupported-change";

pub(super) fn field(hash: &mut Sha256, value: &[u8]) {
    hash.update(value.len().to_le_bytes());
    hash.update(value);
}

fn snapshot(hash: &mut Sha256, path: &Path) -> Result<(), String> {
    field(hash, path.as_os_str().as_bytes());
    let fail = |e| format!("cannot inspect {}: {e}", path.display());
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            field(hash, b"absent");
            return Ok(());
        }
        Err(e) => return Err(fail(e)),
    };
    for number in [meta.dev(), meta.ino(), u64::from(meta.uid()), u64::from(meta.mode())] {
        field(hash, &number.to_le_bytes());
    }
    if meta.is_symlink() {
        field(hash, fs::read_link(path).map_err(fail)?.as_os_str().as_bytes());
    } else if meta.is_file() {
        field(hash, digest(path)?.as_bytes());
    } else {
        return Err(format!("{} is not a file or a link", path.display()));
    }
    Ok(())
}

/// [`snapshot`], and the contents a symlink at `path` leads to.
fn snapshot_followed(hash: &mut Sha256, path: &Path) -> Result<(), String> {
    snapshot(hash, path)?;
    if path.is_symlink() {
        match path.metadata() {
            Ok(meta) if meta.is_file() => field(hash, digest(path)?.as_bytes()),
            Ok(_) => return Err(format!("{} does not lead to a file", path.display())),
            Err(err) if err.kind() == ErrorKind::NotFound => field(hash, b"dangling"),
            Err(err) => return Err(format!("cannot inspect {}: {err}", path.display())),
        }
    }
    Ok(())
}

/// Checks that every directory from the home directory to the ones install writes to is this user's,
/// and that no other user can change it. On a first install that includes the one holding git's global
/// config. As in ADR 0036, a directory only the user's private group can write to passes, since a
/// `002` umask creates those. A managed update runs this before it takes the update lock.
pub(crate) fn check_directories(layout: &Layout, refresh: bool) -> Result<(), Refusal> {
    let unsafe_dir = |path: &Path, why: &str| Refusal::new("unsafe-directory", format!("{} {why}", path.display()));
    if !refresh && (!layout.global_config.starts_with(&layout.home) || layout.global_config.is_symlink()) {
        return Err(Refusal::new(
            UNSUPPORTED,
            format!("{} is a link or outside HOME; run `drawbar install` instead", layout.global_config.display()),
        ));
    }
    let me = rustix::process::geteuid().as_raw();
    let mut private = None;
    let config = layout.global_config.parent().filter(|_| !refresh);
    let drop_in = layout.units.join(LANE_DROP_IN);
    for dir in [&layout.opt, &layout.bin, &layout.units, &layout.lane, &layout.displaced]
        .into_iter()
        .map(PathBuf::as_path)
        .chain(drop_in.parent())
        .chain(config)
    {
        if !dir.starts_with(&layout.home) {
            return Err(unsafe_dir(dir, "is outside HOME, which a managed install does not write to"));
        }
        for entry in dir.ancestors().take_while(|p| p.starts_with(&layout.home)) {
            let meta = match entry.symlink_metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(unsafe_dir(entry, &format!("cannot be inspected: {err}"))),
            };
            if !meta.is_dir() || meta.uid() != me {
                return Err(unsafe_dir(entry, "is not a directory that belongs to this user"));
            }
            let group =
                if meta.mode() & 0o022 == 0o020 { *private.get_or_insert_with(trust::my_private_group) } else { None };
            if others_can_write(entry, &meta, group)? {
                return Err(unsafe_dir(entry, "can be changed by other users; run `chmod go-w` on it"));
            }
        }
    }
    if layout.opt.join(super::UPDATE_LOCK).is_symlink() {
        return Err(unsafe_dir(&layout.opt, "holds an update lock that is a link"));
    }
    Ok(())
}

fn check_links(layout: &Layout) -> Result<(), Refusal> {
    for name in LINKS {
        let link = layout.bin.join(name);
        match classify(layout, name).map_err(|err| format!("cannot read {}: {err}", link.display()))? {
            Slot::Missing | Slot::Ours => {}
            Slot::Legacy | Slot::Directory | Slot::Foreign => {
                return Err(Refusal::new(
                    "foreign-link",
                    format!("{} is not drawbar's, and a managed install replaces no link", link.display()),
                ));
            }
        }
    }
    Ok(())
}

fn describe(layout: &Layout, prepared: &Prepared, refresh: bool) -> Result<Value, Refusal> {
    let unsupported = |what: &str| Refusal::new(UNSUPPORTED, what);
    let operation = if refresh { "refresh" } else { "install" };
    let mut hash = Sha256::new();
    let mut changes = Vec::new();
    let version = crate::version();
    let target = digest(&prepared.exe)?;
    let installed = match layout.binary.symlink_metadata() {
        Ok(meta) if refresh && meta.is_file() => Some(digest(&layout.binary)?),
        Err(err) if !refresh && err.kind() == ErrorKind::NotFound => None,
        Err(err) if err.kind() != ErrorKind::NotFound => {
            return Err(format!("cannot inspect {}: {err}", layout.binary.display()).into());
        }
        Err(_) => return Err(Refusal::new("not-installed", "there is no installed drawbar to refresh")),
        Ok(_) if refresh => return Err(unsupported("the installed drawbar is not a regular file")),
        Ok(_) => {
            return Err(Refusal::new(
                "already-installed",
                format!("{} exists; update it with its own `drawbar update`", layout.binary.display()),
            ));
        }
    };
    changes.push(format!("{} Drawbar {version} in ~/.local/opt/drawbar", if refresh { "Update" } else { "Install" }));
    for (name, slot) in &prepared.slots {
        if refresh && *slot == Slot::Ours {
            continue;
        }
        if refresh || *slot != Slot::Missing {
            return Err(unsupported("a managed install cannot adopt a link, nor a managed update add one"));
        }
        changes.push(format!("Link ~/.local/bin/{name} to Drawbar"));
    }
    if matches!(prepared.config, ConfigStep::Append) {
        if refresh {
            return Err(unsupported("a managed update does not change Git's global config; run `drawbar update`"));
        }
        changes.push("Set init.defaultRefFormat=files in global Git config and record its removal marker".into());
    }
    let mut reload = !prepared.units.is_empty();
    for (name, _) in &prepared.units {
        changes.push(format!("Refresh user unit {name}"));
    }
    if unit_is_ours(&layout.units.join(DRAWBARD)).map_err(|e| e.to_string())? == Some(true) {
        if !refresh {
            return Err(unsupported("a drawbard.service from an earlier install is still there"));
        }
        if let Some(fix) = super::restart_hazard(layout) {
            return Err(unsupported(&format!("a managed update cannot restart {DRAWBARD}; {fix}")));
        }
        changes.push("Restart drawbard if running".into());
    }
    reload |= prepared.lane.describe(layout, refresh, &mut hash, &mut changes)?;
    #[cfg(target_os = "linux")]
    match &prepared.pool {
        super::boat::Plan::Add { slot: Slot::Missing, real } if !refresh => {
            let record = layout.opt.join("real-boat");
            if record.symlink_metadata().is_ok() && fs::read_link(&record).ok().as_deref() != Some(real) {
                return Err(unsupported(&format!(
                    "{} is there and does not lead to {}; move it away first",
                    record.display(),
                    real.display()
                )));
            }
            snapshot_followed(&mut hash, real)?;
            changes.push("Link ~/.local/bin/boat and record the real Boat CLI".into());
            for (name, _) in super::POOL_UNITS {
                changes.push(format!("Write user unit {name}"));
            }
            changes.push(format!("Enable and start {}", super::POOL_TIMER));
            reload = true;
        }
        super::boat::Plan::Leave(_) => changes.push("Leave Boat routing unchanged".into()),
        _ => return Err(unsupported("taking over or removing Boat routing needs `drawbar install`")),
    }
    if reload {
        changes.push("Reload the systemd user manager".into());
    }
    #[cfg(target_os = "linux")]
    {
        let [policy, npm] = crate::lane::agents::files(layout);
        if policy.symlink_metadata().is_ok() {
            changes.push("Keep Boat-only agent routing and npm's script shell".into());
            for line in crate::lane::agents::npm_selection(layout)? {
                field(&mut hash, line.as_bytes());
            }
        }
        snapshot(&mut hash, &policy)?;
        snapshot(&mut hash, &npm)?;
    }
    if layout.config.file.as_deref().is_some_and(|file| file.symlink_metadata().is_ok()) {
        changes.push("Keep the Drawbar config, with its upload permissions and pool limits".into());
    }
    field(&mut hash, layout.systemctl.as_bytes());
    for path in [&layout.binary, &layout.marker, &layout.opt.join("real-boat")] {
        snapshot(&mut hash, path)?;
    }
    if !refresh {
        snapshot(&mut hash, &layout.global_config)?;
    }
    for path in [layout.config.file.clone(), layout.config.old_lane_file()].into_iter().flatten() {
        snapshot_followed(&mut hash, &path)?;
    }
    for name in LINKS.into_iter().chain(crate::lane::SCRIPTS).chain([BOAT]) {
        snapshot(&mut hash, &layout.bin.join(name))?;
        snapshot(&mut hash, &layout.displaced.join(name))?;
    }
    for name in ALL_UNITS.into_iter().chain(LANE_UNITS).map(|(name, _)| name).chain([LANE_DROP_IN]).chain(LANE_RETIRED)
    {
        snapshot(&mut hash, &layout.units.join(name))?;
    }
    let mut response = json!({
        "schema": 1, "operation": operation, "status": "planned", "version": version, "changes": changes,
        "targetSha256": target, "installedSha256": installed,
    });
    field(&mut hash, response.to_string().as_bytes());
    let id: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    response["id"] = Value::String(id);
    Ok(response)
}

fn execute(options: &Options) -> Result<Value, Refusal> {
    let layout = Layout::from_lookup(env)?;
    let refresh = options.refresh_units;
    let prepare = || {
        check_directories(&layout, refresh)?;
        check_links(&layout)?;
        let prepared = prepare_install(&layout, options)?;
        let preview = describe(&layout, &prepared, refresh)?;
        if options.apply_plan.as_ref().is_some_and(|id| preview["id"].as_str() != Some(id)) {
            return Err(Refusal::new("stale-plan", "something the plan covers changed; review a fresh plan"));
        }
        Ok((prepared, preview))
    };
    if options.plan {
        return prepare().map(|(_, preview)| preview);
    }
    if !layout.opt.is_dir() {
        prepare()?;
        fs::create_dir_all(&layout.opt).map_err(|e| format!("cannot create {}: {e}", layout.opt.display()))?;
    }
    check_directories(&layout, refresh)?;
    let _lock = hold_update_lock(&layout, "install", std::env::var_os(UPDATE_LOCK_ENV))
        .map_err(|message| Refusal::new("busy", message))?;
    let (prepared, mut response) = prepare()?;
    match apply_install(&layout, options, prepared) {
        Ok(()) => response["status"] = json!("installed"),
        Err(err) => {
            eprintln!("drawbar: {err}");
            response["status"] = json!("incomplete");
            response["reason"] = json!("install-step-failed");
        }
    }
    Ok(response)
}

pub(super) fn run(options: &Options) -> ExitCode {
    let Ok(mut output) = Report::open() else { return ExitCode::from(FAILED) };
    rustix::process::umask(Mode::from_bits_truncate(0o077));
    let response = execute(options).unwrap_or_else(|refusal| {
        eprintln!("drawbar: {}", refusal.message);
        json!({
            "schema": 1, "operation": if options.refresh_units { "refresh" } else { "install" }, "status": "blocked",
            "reason": refusal.reason, "version": crate::version(),
        })
    });
    if output.send(&response).is_ok() && matches!(response["status"].as_str(), Some("installed" | "planned")) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(FAILED)
    }
}
