//! The `boat` shim and the pool's reaper (ADR 0041, ADR 0044). `drawbar install` links
//! `~/.local/bin/boat` to the installed copy and enables [`POOL_TIMER`] when it finds the real boat
//! CLI and `pool.enabled` holds, and takes both off again when `pool.enabled` is false. A `boat`
//! drawbar did not make is replaced only with `--force`, and kept in the displaced directory for
//! uninstall to put back. Unlike `git`, a `boat` install cannot do leaves the rest of the install
//! alone: it says why and goes on, so `drawbar update` never fails on another pool's shim.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{
    BOAT, Layout, Options, POOL_TIMER, POOL_UNITS, Slot, check_units, classify, install_units, remove_link,
    remove_units_in, systemctl, unit_is_ours,
};
use crate::config;
use crate::pool::boat::{RECORDED, discover, runs_through};
use crate::resolve::has_drawbar_marker;

/// What install does about the `boat` shim, decided before anything changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Leave it as it is, for the reason given.
    Leave(String),
    /// Record the real boat, enable the reaper and link the shim, moving aside a `boat` drawbar did
    /// not make.
    Add {
        /// What sits at `~/.local/bin/boat` now.
        slot: Slot,
        /// The real boat CLI.
        real: PathBuf,
    },
    /// Take the shim and the reaper off, as `pool.enabled = false` asks.
    Remove,
}

/// Decides what install does about the `boat` shim. `--refresh-units` adds nothing, as `drawbar
/// update` adds nothing the user does not have (ADR 0018).
///
/// # Errors
///
/// When `~/.local/bin/boat` or a pool unit cannot be read.
pub fn plan(layout: &Layout, options: &Options) -> Result<Plan, String> {
    if options.refresh_units {
        return Ok(Plan::Leave(String::new()));
    }
    let cfg = config::load_at(&layout.config, |_| {}).pool;
    let link = layout.bin.join(BOAT);
    let slot = classify(layout, BOAT).map_err(|err| format!("cannot read {}: {err}", link.display()))?;
    if !cfg.enabled {
        let recorded = layout.home.join(RECORDED).symlink_metadata().is_ok();
        return Ok(if slot == Slot::Ours || recorded || pool_units_installed(layout)? {
            Plan::Remove
        } else {
            Plan::Leave("pool.enabled is false, so the boat shim is not installed".to_owned())
        });
    }
    let real = match discover(cfg.boat.as_deref(), std::env::var_os("PATH"), Some(&layout.home)) {
        Ok(real) => real,
        Err(why) => return Ok(Plan::Leave(format!("left the boat shim off: {why}"))),
    };
    let leave = |why: String| Ok(Plan::Leave(format!("left the boat shim off: {why}")));
    if runs_through(&real, &link) || has_drawbar_marker(&real).unwrap_or(true) {
        return leave(format!(
            "{} is the boat shim's own place or drawbar itself, not the real boat CLI; keep the real one elsewhere and \
             set pool.boat to it",
            real.display()
        ));
    }
    match slot {
        Slot::Directory => return leave(format!("{} is a directory", link.display())),
        Slot::Foreign | Slot::Legacy if !options.force => {
            return leave(format!(
                "{} is not drawbar's; disable any other pool's reaper timer and stop its service first, then pass \
                 --force to replace it (uninstall puts it back)",
                link.display()
            ));
        }
        Slot::Foreign | Slot::Legacy if layout.displaced.join(BOAT).symlink_metadata().is_ok() => {
            return leave(format!("{} already holds a replaced boat; move it away first", layout.displaced.display()));
        }
        _ => {}
    }
    if let Err(why) = check_units(layout, &POOL_UNITS, &POOL_UNITS) {
        return leave(why.trim_end_matches(", nothing was changed").to_owned());
    }
    println!("drawbar: the boat pool calls the real boat at {}", real.display());
    Ok(Plan::Add { slot, real })
}

fn pool_units_installed(layout: &Layout) -> Result<bool, String> {
    for (name, _) in POOL_UNITS {
        let path = layout.units.join(name);
        if unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? == Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Carries out `plan`.
///
/// # Errors
///
/// The step that failed.
pub fn apply(layout: &Layout, plan: Plan) -> Result<(), String> {
    match plan {
        Plan::Leave(why) if why.is_empty() => Ok(()),
        Plan::Leave(why) => {
            println!("drawbar: {why}");
            Ok(())
        }
        Plan::Remove => {
            remove_units_in(layout, &POOL_UNITS)?;
            remove_link(layout, BOAT)?;
            forget(layout)?;
            println!("drawbar: took the boat shim and the pool's reaper off, as pool.enabled = false asks");
            Ok(())
        }
        Plan::Add { slot, real } => add(layout, slot, &real),
    }
}

/// Points [`RECORDED`] at `real`.
fn record(layout: &Layout, real: &Path) -> Result<(), String> {
    let link = layout.home.join(RECORDED);
    let tmp = layout.opt.join(format!(".real-boat-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    symlink(real, &tmp)
        .and_then(|()| fs::rename(&tmp, &link))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .map_err(|err| format!("cannot record the real boat in {}: {err}", link.display()))
}

/// Removes [`RECORDED`].
///
/// # Errors
///
/// When it cannot be removed.
pub fn forget(layout: &Layout) -> Result<(), String> {
    let link = layout.home.join(RECORDED);
    match fs::remove_file(&link) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(format!("cannot remove {}: {err}", link.display())),
        _ => Ok(()),
    }
}

fn add(layout: &Layout, slot: Slot, real: &Path) -> Result<(), String> {
    record(layout, real)?;
    install_units(layout, &Options::default(), &POOL_UNITS)?;
    systemctl(layout, &["enable", "--now", POOL_TIMER], Stdio::inherit()).map_err(|err| {
        format!("{err}; the units are in {}, and drawbar uninstall removes them", layout.units.display())
    })?;
    println!("drawbar: enabled {POOL_TIMER}, which reaps the boat pool every minute");
    super::link(layout, BOAT, slot)?;
    if slot != Slot::Ours {
        println!(
            "drawbar: {} is the boat shim, so agents' boat sandboxes now come from the pool",
            layout.bin.join(BOAT).display()
        );
    }
    if !matches!(slot, Slot::Ours | Slot::Missing) {
        println!(
            "drawbar: next step: stop and disable the reaper timer and stop the reaper service of the boat pool you \
             replaced, if it has them; drawbar does not, and that reaper may stop or delete sandboxes drawbar's pool \
             hands out"
        );
    }
    Ok(())
}
