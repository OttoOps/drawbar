//! The cargo lane's part of `drawbar install` and `drawbar uninstall` (ADR 0041).
//!
//! On Linux, with the systemd user manager reachable and `lane.enabled` not `false`, install writes
//! the lane directory ([`crate::lane`]), links each of [`crate::lane::SCRIPTS`] in `~/.local/bin` to
//! the installed copy, and writes [`UNITS`] and the slice's CPU drop-in [`DROP_IN`], each with
//! drawbar's unit header. It enables no timer and starts no unit. When an entry in its way is not
//! drawbar's, or the user manager does not answer, install leaves the lane off and says why, and
//! installs the rest. With `lane.enabled = false`, install removes a lane it installed, as
//! uninstall does. `install --refresh-units`, which `drawbar update` runs, leaves the lane alone.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{Layout, Loaded, Options, Slot, UNIT_HEADER, classify, fragments, loads_ours, systemctl, unit_is_ours};
use crate::config;
use crate::lane::{self as embedded, Removal};

/// The cargo lane's systemd user units, by file name, from `contrib/cargo-lane/systemd`. The
/// services' `@PREFIX@` and `@PATH@` are filled in when install writes them.
pub const UNITS: [(&str, &str); 6] = [
    ("cargo-lane.slice", include_str!("../../contrib/cargo-lane/systemd/cargo-lane.slice")),
    ("cargo-lane-sccache.service", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-sccache.service")),
    ("cargo-lane-golden.service", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-golden.service")),
    ("cargo-lane-golden.timer", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-golden.timer")),
    ("cargo-lane-pool.service", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-pool.service")),
    ("cargo-lane-pool.timer", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-pool.timer")),
];
/// The slice's drop-in that caps its CPU at half the CPUs, relative to the unit directory.
pub const DROP_IN: &str = "cargo-lane.slice.d/50-cargo-lane-cpu.conf";
/// The timers uninstall disables and stops.
pub const TIMERS: [&str; 2] = ["cargo-lane-golden.timer", "cargo-lane-pool.timer"];
/// The services uninstall stops: a golden refresh, the reaper, which may be stopping sandboxes, and
/// the sccache server.
pub const SERVICES: [&str; 3] = ["cargo-lane-golden.service", "cargo-lane-pool.service", "cargo-lane-sccache.service"];
const HEADER_REST: &str = " drawbar install writes this file for the cargo lane, and drawbar uninstall removes it.\n";
const TEMPLATE_EXEC: &str = "\"@PREFIX@/bin/cargo-lane\"";
const LINKED_EXEC: &str = "%h/.local/bin/cargo-lane";
const SERVICE_PATH: [&str; 5] = ["%h/.local/bin", "%h/.cargo/bin", "/usr/local/bin", "/usr/bin", "/bin"];

/// What install does with the lane, decided before it changes anything.
pub(super) enum Plan {
    /// Nothing, with the line to print, if any.
    Leave(Option<String>),
    /// Remove the lane, which the config switched off.
    Remove,
    /// Install the lane: these links, found as these slots, and these unit files.
    Install { links: Vec<(&'static str, Slot)>, files: Vec<(PathBuf, String)> },
}

/// Decides what install does with the lane. It reads, and asks systemd what it loads, but changes
/// nothing.
///
/// # Errors
///
/// The error from reading an entry install would replace.
pub(super) fn plan(layout: &Layout, options: &Options) -> Result<Plan, String> {
    if options.refresh_units || !cfg!(target_os = "linux") {
        return Ok(Plan::Leave(None));
    }
    let settings = config::load_at(&layout.config, |line| eprintln!("{line}"));
    if !settings.lane.enabled {
        return Ok(if installed(layout)? {
            Plan::Remove
        } else {
            Plan::Leave(Some(format!("left the cargo lane off: {}", switched_off(layout))))
        });
    }
    let leave =
        |why: String| -> Result<Plan, String> { Ok(Plan::Leave(Some(format!("left the cargo lane off: {why}")))) };
    let files = files(layout, &search_path());
    for (path, _) in &files {
        if unit_is_ours(path).map_err(|err| format!("cannot read {}: {err}", path.display()))? == Some(false) {
            return leave(format!("{} is not drawbar's; move it away and run drawbar install again", path.display()));
        }
    }
    let mut links = Vec::new();
    for name in embedded::SCRIPTS {
        let link = layout.bin.join(name);
        let slot = classify(layout, name).map_err(|err| format!("cannot read {}: {err}", link.display()))?;
        let aside = layout.displaced.join(name);
        match slot {
            Slot::Missing | Slot::Ours => {}
            Slot::Directory => return leave(format!("{} is a directory", link.display())),
            Slot::Legacy | Slot::Foreign if !options.force => {
                return leave(format!(
                    "{} is not drawbar's; pass --force to replace it (uninstall puts it back)",
                    link.display()
                ));
            }
            Slot::Legacy | Slot::Foreign if aside.symlink_metadata().is_ok() => {
                return leave(format!("{} already holds a replaced {name}; move it away first", aside.display()));
            }
            Slot::Legacy | Slot::Foreign => {}
        }
        links.push((name, slot));
    }
    if let Err(err) = systemctl(layout, &["show-environment"], Stdio::null()) {
        return leave(format!("the systemd user manager is not reachable ({err})"));
    }
    let names: Vec<&str> = UNITS.iter().map(|(name, _)| *name).collect();
    let loaded = match fragments(layout, &names) {
        Ok(loaded) => loaded,
        Err(err) => return leave(err),
    };
    for Loaded { name, fragment, .. } in loaded {
        if !loads_ours(layout, &name, fragment.as_deref()) {
            return leave(format!(
                "systemd loads {name} from {}, not from {}; move that file away and run drawbar install again",
                fragment.unwrap_or_default().display(),
                layout.units.display()
            ));
        }
    }
    Ok(Plan::Install { links, files })
}

/// Carries out `plan`.
///
/// # Errors
///
/// A message naming the step that failed.
pub(super) fn apply(layout: &Layout, plan: Plan) -> Result<(), String> {
    match plan {
        Plan::Leave(None) => Ok(()),
        Plan::Leave(Some(line)) => {
            println!("drawbar: {line}");
            Ok(())
        }
        Plan::Remove => {
            println!("drawbar: removing the cargo lane: {}", switched_off(layout));
            let mut failures: Vec<String> = remove_units(layout).err().into_iter().collect();
            if units_left(layout) {
                println!("drawbar: kept the cargo lane's links while its units are installed");
            } else {
                let links = embedded::SCRIPTS.iter().map(|name| super::remove_link(layout, name));
                failures.extend(links.chain([remove_dirs(layout)]).filter_map(Result::err));
            }
            if failures.is_empty() { Ok(()) } else { Err(failures.join("; ")) }
        }
        Plan::Install { links, files } => install(layout, &links, &files),
    }
}

fn install(layout: &Layout, links: &[(&'static str, Slot)], files: &[(PathBuf, String)]) -> Result<(), String> {
    let name = embedded::dir_name();
    let dir = layout.lane.join(&name);
    let wrote = embedded::ensure(&layout.lane, &dir)
        .map_err(|err| format!("cannot write the cargo lane to {}: {err}", dir.display()))?;
    if wrote {
        println!("drawbar: wrote the cargo lane to {}", dir.display());
    } else {
        println!("drawbar: the cargo lane is already in {}", dir.display());
    }
    for (name, slot) in links {
        super::link(layout, name, *slot)?;
    }
    for (path, contents) in files {
        let fail = |err: io::Error| format!("cannot write {}: {err}", path.display());
        fs::create_dir_all(path.parent().unwrap_or(&layout.units)).map_err(fail)?;
        super::write_atomic(path, contents.as_bytes()).map_err(fail)?;
        println!("drawbar: wrote {}", path.display());
    }
    systemctl(layout, &["daemon-reload"], Stdio::inherit()).map_err(|err| {
        format!("{err}; the cargo lane's units are in {}, and drawbar uninstall removes them", layout.units.display())
    })?;
    report(embedded::remove_unused(&layout.lane, Some(&name))?);
    println!(
        "drawbar: installed the cargo lane: cargo builds, tests and lints now run in cargo-lane.slice, capped at \
         half the CPUs and half the memory; to switch it off, set enabled = false under [lane] in {} and run \
         drawbar install again",
        config_file(layout)
    );
    Ok(())
}

/// The unit files install writes, by absolute path, with their contents: [`UNITS`] with
/// `ExecStart` running `~/.local/bin/cargo-lane` and `PATH` from `path`, then [`DROP_IN`].
fn files(layout: &Layout, path: &str) -> Vec<(PathBuf, String)> {
    let header = format!("{UNIT_HEADER}{HEADER_REST}");
    let mut out: Vec<(PathBuf, String)> = UNITS
        .iter()
        .map(|(name, template)| {
            let body = template.replace(TEMPLATE_EXEC, LINKED_EXEC).replace("@PATH@", path);
            (layout.units.join(name), format!("{header}{body}"))
        })
        .collect();
    out.push((layout.units.join(DROP_IN), format!("{header}[Slice]\nCPUQuota={}%\n", cpus() * 50)));
    out
}

/// The `PATH` the lane's services run with: [`SERVICE_PATH`], with the directories where `boat` and
/// `sccache` are found on this `PATH` added when they are not in it already and a unit can hold them.
fn search_path() -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = |tool: &'static str| {
        std::env::split_paths(&path)
            .find(|dir| dir.is_absolute() && is_executable(&dir.join(tool)))
            .map(|dir| (tool, dir))
    };
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    let default = |dir: &Path| {
        SERVICE_PATH.iter().any(|entry| match entry.strip_prefix("%h/") {
            Some(rest) => home.as_deref().is_some_and(|home| dir == home.join(rest)),
            None => dir == Path::new(entry),
        })
    };
    let mut entries: Vec<String> = SERVICE_PATH.iter().map(|entry| (*entry).to_owned()).collect();
    for (tool, dir) in [found("boat"), found("sccache")].into_iter().flatten() {
        if default(&dir) {
            continue;
        }
        match unit_path_entry(dir.as_os_str()) {
            Some(entry) if tool == "boat" => entries.insert(1, entry),
            Some(entry) => entries.push(entry),
            None => println!(
                "drawbar: the cargo lane's services cannot put {} on their PATH, so they will not find {tool} there",
                dir.display()
            ),
        }
    }
    entries.join(":")
}

/// `dir` written for a quoted `Environment=PATH=` value, or `None` when it holds a character such a
/// value cannot carry: a quote, a backslash, a colon, a control character, or bytes that are not
/// UTF-8.
fn unit_path_entry(dir: &OsStr) -> Option<String> {
    let text = std::str::from_utf8(dir.as_bytes()).ok()?;
    let plain = !text.chars().any(|c| matches!(c, '"' | '\\' | ':') || c.is_control());
    plain.then(|| text.replace('%', "%%"))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The CPUs this process may run on, as `nproc` counts them.
fn cpus() -> u32 {
    affinity()
        .filter(|&count| count > 0)
        .or_else(|| std::thread::available_parallelism().ok().and_then(|n| u32::try_from(n.get()).ok()))
        .unwrap_or(1)
}

#[cfg(target_os = "linux")]
fn affinity() -> Option<u32> {
    rustix::thread::sched_getaffinity(None).ok().map(|set| set.count())
}

#[cfg(not(target_os = "linux"))]
fn affinity() -> Option<u32> {
    None
}

/// Whether any part of the lane is installed: a link to the installed copy, a lane unit drawbar
/// wrote, or the lane's directory.
fn installed(layout: &Layout) -> Result<bool, String> {
    for name in embedded::SCRIPTS {
        let link = layout.bin.join(name);
        if classify(layout, name).map_err(|err| format!("cannot read {}: {err}", link.display()))? == Slot::Ours {
            return Ok(true);
        }
    }
    Ok(units_left(layout) || layout.lane.symlink_metadata().is_ok())
}

/// Whether a unit file of the lane that drawbar wrote is still installed.
pub(super) fn units_left(layout: &Layout) -> bool {
    unit_paths(layout).any(|path| unit_is_ours(&path).ok().flatten() == Some(true))
}

fn unit_paths(layout: &Layout) -> impl Iterator<Item = PathBuf> + '_ {
    UNITS.iter().map(|(name, _)| *name).chain([DROP_IN]).map(|name| layout.units.join(name))
}

/// Disables and stops the lane's timers, stops its pool and sccache services, then removes every
/// lane unit file drawbar wrote and reloads systemd. A unit systemd loads from another file is left
/// running. When disabling or stopping fails, the unit files stay, so uninstall can stop them later.
///
/// # Errors
///
/// A message naming the step that failed.
pub(super) fn remove_units(layout: &Layout) -> Result<(), String> {
    let mut ours = Vec::new();
    for path in unit_paths(layout) {
        match unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? {
            Some(true) => ours.push(path),
            Some(false) => println!("drawbar: left {} alone: drawbar did not write it", path.display()),
            None => {}
        }
    }
    if ours.is_empty() {
        return Ok(());
    }
    let kept = |err: String| {
        format!("{err}; kept the cargo lane's units in {} so uninstall can stop them later", layout.units.display())
    };
    let mut running: Vec<&str> =
        TIMERS.iter().chain(&SERVICES).copied().filter(|name| ours.contains(&layout.units.join(name))).collect();
    if !running.is_empty() {
        for Loaded { name, fragment, .. } in fragments(layout, &running).map_err(kept)? {
            if !loads_ours(layout, &name, fragment.as_deref()) {
                println!(
                    "drawbar: left {name} running: systemd loads it from {}",
                    fragment.unwrap_or_default().display()
                );
                running.retain(|n| *n != name);
            }
        }
    }
    let (timers, services): (Vec<&str>, Vec<&str>) = running.into_iter().partition(|name| TIMERS.contains(name));
    if !timers.is_empty() {
        let args: Vec<&str> = ["disable", "--now"].into_iter().chain(timers.iter().copied()).collect();
        systemctl(layout, &args, Stdio::inherit()).map_err(kept)?;
        println!("drawbar: stopped and disabled {}", timers.join(" and "));
    }
    if !services.is_empty() {
        let args: Vec<&str> = ["stop"].into_iter().chain(services.iter().copied()).collect();
        systemctl(layout, &args, Stdio::inherit()).map_err(kept)?;
        println!("drawbar: stopped {}", services.join(" and "));
    }
    for path in ours {
        fs::remove_file(&path).map_err(|err| format!("cannot remove {}: {err}", path.display()))?;
        println!("drawbar: removed {}", path.display());
    }
    if let Some(dir) = layout.units.join(DROP_IN).parent() {
        match fs::remove_dir(dir) {
            Err(err) if !matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty) => {
                return Err(format!("cannot remove {}: {err}", dir.display()));
            }
            _ => {}
        }
    }
    systemctl(layout, &["daemon-reload"], Stdio::inherit()).map_err(|err| {
        format!("{err}; the cargo lane's units are stopped and removed, so run `systemctl --user daemon-reload`")
    })
}

/// Removes every lane directory no run holds, then the directory that holds them once it is empty.
///
/// # Errors
///
/// A message naming the directory that could not be read or removed.
pub(super) fn remove_dirs(layout: &Layout) -> Result<(), String> {
    report(embedded::remove_unused(&layout.lane, None)?);
    match fs::remove_dir(&layout.lane) {
        Ok(()) => println!("drawbar: removed {}", layout.lane.display()),
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty) => {}
        Err(err) => return Err(format!("cannot remove {}: {err}", layout.lane.display())),
    }
    Ok(())
}

fn report(removals: Vec<Removal>) {
    for removal in removals {
        match removal {
            Removal::Removed(dir) => println!("drawbar: removed {}", dir.display()),
            Removal::InUse(dir) => println!(
                "drawbar: kept {}: a cargo run still uses it; drawbar install or uninstall removes it once no run does",
                dir.display()
            ),
        }
    }
}

fn config_file(layout: &Layout) -> String {
    layout
        .config
        .file
        .as_deref()
        .map_or_else(|| "~/.config/drawbar/config.toml".to_owned(), |file| file.display().to_string())
}

fn switched_off(layout: &Layout) -> String {
    format!("enabled = false under [lane] in {}", config_file(layout))
}
