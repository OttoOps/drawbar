//! The boat pool's checks (ADR 0041): the `boat` shim in `~/.local/bin`, that it comes first on
//! `PATH`, the real boat it calls, the pool's boat config, its reaper timer, and its state.

use std::path::Path;
use std::process::{Command, Stdio};

use super::{Check, Context, is_executable_file};
use crate::install::{BOAT, POOL_TIMER, Slot, classify, unit_is_ours};
use crate::pool::boat::{SERVICE_PATH, locate, private_dir};
use crate::pool::state::{Store, dir_from_lookup};
use crate::resolve;

/// The pool's checks.
#[must_use]
pub fn checks(ctx: &Context<'_>) -> Vec<Check> {
    let Some(layout) = ctx.layout() else {
        return vec![Check::skip("pool.shim", "HOME is not an absolute path, so ~/.local/bin is unknown")];
    };
    let cfg = &ctx.settings().pool;
    let link = layout.bin.join(BOAT);
    let shown = link.display();
    let slot = match classify(&layout, BOAT) {
        Ok(slot) => slot,
        Err(err) => return vec![Check::fail("pool.shim", format!("cannot read {shown}: {err}"), "make it readable")],
    };
    let ours = slot == Slot::Ours;
    let real = locate(cfg.boat.as_deref(), (ctx.var)("PATH"), Some(&layout.home));
    let shim = match (&real, slot) {
        _ if !cfg.enabled && ours => Check::warn(
            "pool.shim",
            format!("pool.enabled is false, but {shown} is still the boat shim"),
            "run `drawbar install`, which takes it off",
        ),
        _ if !cfg.enabled => Check::ok("pool.shim", "pool.enabled is false, so the boat shim is off"),
        (Err(why), Slot::Ours) => Check::fail(
            "pool.shim",
            format!("{shown} is the boat shim, but it finds no real boat: {why}"),
            "install the boat CLI, or set pool.boat to its absolute path",
        ),
        (Err(why), Slot::Foreign | Slot::Legacy) => Check::fail(
            "pool.shim",
            format!("{shown} is not drawbar's boat shim, and drawbar could not locate the real boat CLI: {why}"),
            "disable the other pool's reaper timer and stop its service first, set pool.boat to the real boat CLI's \
             absolute path outside ~/.local/bin and run `drawbar install --force`, or set pool.enabled = false to \
             keep it",
        ),
        (Err(why), Slot::Directory) => Check::fail(
            "pool.shim",
            format!("{shown} is a directory, not the boat shim: {why}"),
            format!("move {shown} out of the way, or set pool.enabled = false to leave the boat shim off"),
        ),
        (Err(why), Slot::Missing) if cfg.boat.is_some() => Check::fail(
            "pool.shim",
            why.clone(),
            "set pool.boat to the real boat CLI's absolute path outside ~/.local/bin, or unset it",
        ),
        (Err(_), Slot::Missing) => Check::ok("pool.shim", "no real boat CLI is installed, so the boat pool is off"),
        (Ok(real), Slot::Ours) => {
            Check::ok("pool.shim", format!("{shown} is the boat shim, which calls the real boat at {}", real.display()))
        }
        (Ok(_), Slot::Missing) => Check::fail(
            "pool.shim",
            format!("{shown} is missing, so agents' boat sandboxes skip the pool"),
            "run `drawbar install`, or set pool.enabled = false to leave the boat shim off",
        ),
        (Ok(_), Slot::Directory) => Check::fail(
            "pool.shim",
            format!("{shown} is a directory, not the boat shim"),
            format!("move {shown} out of the way, then run `drawbar install`"),
        ),
        (Ok(real), Slot::Foreign | Slot::Legacy) => Check::fail(
            "pool.shim",
            format!(
                "{shown} is not drawbar's boat shim, so agents' boat sandboxes skip the pool (real boat at {})",
                real.display()
            ),
            "disable the other pool's reaper timer and stop its service first, then run `drawbar install --force` \
             (uninstall puts the old one back), or set pool.enabled = false to keep it",
        ),
    };
    let mut out = vec![shim];
    if !ours || !cfg.enabled {
        return out;
    }
    let first = ctx.path_dirs().into_iter().map(|dir| dir.join(BOAT)).find(|boat| is_executable_file(boat));
    out.push(match first {
        Some(boat) if resolve::is_drawbar_binary(&boat) => {
            Check::ok("pool.path", format!("boat on PATH is {}, the boat shim", boat.display()))
        }
        Some(boat) => Check::fail(
            "pool.path",
            format!("boat on PATH is {}, not the boat shim, so agents skip the pool", boat.display()),
            format!("put {} ahead of {} on PATH", layout.bin.display(), boat.parent().unwrap_or(&boat).display()),
        ),
        None => Check::fail("pool.path", "no boat on PATH", super::PATH_FIX),
    });
    out.push(match &cfg.boat_config_home {
        None => Check::ok("pool.credential", "the pool's boat calls use boat's default config"),
        Some(dir) => match private_dir(dir) {
            Ok(()) => {
                Check::ok("pool.credential", format!("the pool's boat calls use the boat config in {}", dir.display()))
            }
            Err(why) => Check::fail(
                "pool.credential",
                format!("{why}, so every pool call fails"),
                format!("make {} a directory only you can write, or unset pool.boat_config_home", dir.display()),
            ),
        },
    });
    if let Ok(real) = &real {
        out.push(reaper(ctx, &layout, real));
    }
    out.push(state(ctx));
    out
}

fn state(ctx: &Context<'_>) -> Check {
    let Some(dir) = dir_from_lookup(ctx.var) else {
        return Check::skip("pool.state", "neither XDG_STATE_HOME nor HOME is an absolute path");
    };
    if !dir.exists() {
        return Check::ok("pool.state", "the pool holds no sandboxes yet");
    }
    match Store::open(dir).and_then(|store| store.read()) {
        Ok(data) => Check::ok("pool.state", format!("the pool's state holds {} sandboxes", data.members.len())),
        Err(why) => Check::fail("pool.state", why, "move the pool state aside and run `drawbar pool reap`"),
    }
}

fn reaper(ctx: &Context<'_>, layout: &crate::install::Layout, real: &Path) -> Check {
    let unit = layout.units.join(POOL_TIMER);
    if unit_is_ours(&unit).ok().flatten() != Some(true) {
        return Check::fail(
            "pool.reaper",
            format!("{POOL_TIMER} is not installed, so idle pool sandboxes run until their auto-stop"),
            "run `drawbar install`",
        );
    }
    let problem = match locate(ctx.settings().pool.boat.as_deref(), Some(SERVICE_PATH.into()), Some(&layout.home)) {
        Err(why) => Some(format!("finds no real boat: {why}")),
        Ok(boat) if boat.canonicalize().ok() != real.canonicalize().ok() => {
            Some(format!("runs the boat at {}, while the shim runs {}", boat.display(), real.display()))
        }
        Ok(_) => None,
    };
    if let Some(problem) = problem {
        return Check::fail(
            "pool.reaper",
            format!("{POOL_TIMER} is installed, but its service {problem}"),
            "run `drawbar install`, which records where the real boat is, or set pool.boat to its absolute path",
        );
    }
    let systemctl = (ctx.var)(crate::install::SYSTEMCTL_ENV).unwrap_or_else(|| "systemctl".into());
    let is = |state: &str| {
        Command::new(&systemctl)
            .args(["--user", state, "--quiet", POOL_TIMER])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    match (is("is-enabled"), is("is-active")) {
        (true, true) => Check::ok("pool.reaper", format!("{POOL_TIMER} is installed, enabled and active")),
        (enabled, _) => Check::warn(
            "pool.reaper",
            format!(
                "{POOL_TIMER} is installed but {}, so idle pool sandboxes run until their auto-stop",
                if enabled { "not active" } else { "not enabled" }
            ),
            format!("run `systemctl --user enable --now {POOL_TIMER}`"),
        ),
    }
}
