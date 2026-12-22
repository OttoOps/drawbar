use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::ExitCode;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    ALL_UNITS, BOAT, ConfigStep, DRAWBARD, FAILED, LANE_DROP_IN, LANE_RETIRED, LANE_UNITS, LINKS, Layout, Options,
    Prepared, Slot, UPDATE_LOCK_ENV, apply_install, env, hold_update_lock, prepare_install, unit_is_ours,
};
use crate::operation::{Report, digest};

fn field(hash: &mut Sha256, value: &[u8]) {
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
        return Err("a managed path has an unexpected type".into());
    }
    Ok(())
}

fn check_directories(layout: &Layout) -> Result<(), String> {
    for dir in [&layout.opt, &layout.bin, &layout.units, &layout.lane, &layout.displaced] {
        if !dir.starts_with(&layout.home) {
            return Err("managed installation requires user directories under HOME".into());
        }
        for entry in dir.ancestors().take_while(|p| p.starts_with(&layout.home)) {
            match entry.symlink_metadata() {
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Ok(m) if m.is_dir() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o022 == 0 => {}
                _ => return Err("managed install needs user-owned directories without shared write access".into()),
            }
        }
    }
    if !layout.global_config.starts_with(&layout.home)
        || layout.global_config.is_symlink()
        || layout.opt.join(super::UPDATE_LOCK).is_symlink()
    {
        return Err("nonstandard Git configuration or lock requires a standalone install".into());
    }
    Ok(())
}

fn describe(layout: &Layout, prepared: &Prepared, refresh: bool) -> Result<Value, String> {
    let operation = if refresh { "refresh" } else { "install" };
    let mut hash = Sha256::new();
    let mut changes = Vec::new();
    let version = crate::version();
    let target = digest(&prepared.exe)?;
    let installed = match layout.binary.symlink_metadata() {
        Ok(meta) if refresh && meta.is_file() => Some(digest(&layout.binary)?),
        Err(err) if !refresh && err.kind() == ErrorKind::NotFound => None,
        _ => return Err("expected a fresh installation or an owned refresh".into()),
    };
    changes.push(format!("{} Drawbar {version} in ~/.local/opt/drawbar", if refresh { "Update" } else { "Install" }));
    for (name, slot) in &prepared.slots {
        if refresh && *slot == Slot::Ours {
            continue;
        }
        if refresh || *slot != Slot::Missing {
            return Err("managed installs cannot replace or adopt links".into());
        }
        changes.push(format!("Link ~/.local/bin/{name} to Drawbar"));
    }
    if matches!(prepared.config, ConfigStep::Append) {
        if refresh {
            return Err("a new Git configuration change needs a standalone install".into());
        }
        changes.push("Set init.defaultRefFormat=files in global Git config and record its removal marker".into());
    }
    for (name, _) in &prepared.units {
        changes.push(format!("Refresh user unit {name}"));
    }
    if unit_is_ours(&layout.units.join(DRAWBARD)).map_err(|e| e.to_string())? == Some(true) {
        if !refresh || super::restart_hazard(layout).is_some() {
            return Err("check the existing drawbard service using a standalone install".into());
        }
        changes.push("Restart drawbard if running".into());
    }
    prepared.lane.describe(layout, refresh, &mut changes)?;
    #[cfg(target_os = "linux")]
    match &prepared.pool {
        super::boat::Plan::Add { slot: Slot::Missing, real } if !refresh => {
            snapshot(&mut hash, real)?;
            field(&mut hash, digest(real)?.as_bytes());
            changes.push("Link ~/.local/bin/boat and record the real Boat CLI".into());
            for (name, _) in super::POOL_UNITS {
                changes.push(format!("Write user unit {name}"));
            }
            changes.push(format!("Enable and start {}", super::POOL_TIMER));
        }
        super::boat::Plan::Leave(_) => changes.push("Leave Boat routing and pool settings unchanged".into()),
        _ => return Err("Boat takeover or removal needs a standalone install".into()),
    }
    for path in [&layout.binary, &layout.global_config, &layout.marker, &layout.opt.join("real-boat")] {
        snapshot(&mut hash, path)?;
    }
    for path in [layout.config.file.clone(), layout.config.old_lane_file()].into_iter().flatten() {
        snapshot(&mut hash, &path)?;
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

fn execute(options: &Options) -> Result<Value, String> {
    let layout = Layout::from_lookup(env)?;
    let prepare = || {
        check_directories(&layout)?;
        let prepared = prepare_install(&layout, options)?;
        let preview = describe(&layout, &prepared, options.refresh_units)?;
        if options.apply_plan.as_ref().is_some_and(|id| preview["id"].as_str() != Some(id)) {
            return Err("the installation plan changed, review a fresh plan".to_owned());
        }
        Ok((prepared, preview))
    };
    if options.plan {
        return prepare().map(|(_, preview)| preview);
    }
    if !layout.opt.is_dir() {
        prepare()?;
        fs::create_dir_all(&layout.opt).map_err(|e| e.to_string())?;
    }
    check_directories(&layout)?;
    let _lock = hold_update_lock(&layout, "install", std::env::var_os(UPDATE_LOCK_ENV))?;
    let (prepared, mut response) = prepare()?;
    match apply_install(&layout, options, prepared) {
        Ok(()) => response["status"] = json!("installed"),
        Err(err) => {
            eprintln!("drawbar: {err}");
            response["status"] = json!("incomplete");
        }
    }
    Ok(response)
}

pub(super) fn run(options: &Options) -> ExitCode {
    let Ok(mut output) = Report::open() else { return ExitCode::from(FAILED) };
    let response = crate::lease::with_umask(0o077, || execute(options)).unwrap_or_else(|err| {
        eprintln!("drawbar: {err}");
        json!({"schema": 1, "operation": if options.refresh_units {"refresh"} else {"install"}, "status": "blocked"})
    });
    if output.send(&response).is_ok() && matches!(response["status"].as_str(), Some("installed" | "planned")) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(FAILED)
    }
}
