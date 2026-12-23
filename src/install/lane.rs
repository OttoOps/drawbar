//! The cargo lane's part of `drawbar install` and `drawbar uninstall` (ADR 0041).
//!
//! On Linux, with the systemd user manager reachable and `lane.enabled` not `false`, install writes
//! the lane directory ([`crate::lane`]), links each of [`crate::lane::SCRIPTS`] in `~/.local/bin` to
//! the installed copy, and writes [`UNITS`] and the slice's CPU drop-in [`DROP_IN`], each with
//! drawbar's unit header. It enables no timer and starts no unit. When an entry in its way is not
//! drawbar's, or the user manager does not answer, install leaves the lane off and says why, and
//! installs the rest. With `lane.enabled = false`, install removes a lane it installed, as
//! uninstall does.
//!
//! `install --refresh-units`, which `drawbar update` runs, carries a lane that is installed: it
//! writes this binary's lane directory and rewrites each lane unit drawbar wrote that differs from
//! this binary's. It adds no lane where there is none, and says how to add one.
//!
//! Both take over a lane that `contrib/cargo-lane/install.sh` installed, which they recognize by its
//! [`LEGACY_MARKER`]: a link only when the filesystem resolves it to `bin/<name>` in the marked
//! directory, and a unit only when it is one of [`UNITS`], [`RETIRED`] or [`DROP_IN`] as `install.sh`
//! wrote it from the marked directory. Each one replaced waits in the displaced directory, where
//! uninstall, or switching the lane off, takes it back from. The marked directory and cargo-lane's
//! state stay where they are.
//!
//! Both also stop and take away the [`RETIRED`] units an earlier lane had: drawbar's own are removed,
//! and `install.sh`'s wait in the displaced directory like any unit install replaced (ADR 0045).
//!
//! When the lane's links are drawbar's after install, and cargo-lane's old config is there, install
//! moves its keys into drawbar's config file ([`config::convert`]) before it swaps the binary, and
//! renames the old file with [`config::convert::MOVED_SUFFIX`] once the lane is in place, so the old
//! lane reads the old file and the new one reads drawbar's at every moment. When the old file or
//! drawbar's config file cannot be read, drawbar ignores its config file, or the moved keys would
//! take that file past [`config::MAX_CONFIG_BYTES`], install stops before it changes anything; when
//! writing or renaming fails, install fails. Either way the old file stays for the next install.
//! Uninstall, and switching the lane off, rename it back once the lane's links are gone.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::iter;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use sha2::Sha256;

use super::{Layout, Loaded, Options, Slot, UNIT_HEADER, classify, fragments, loads_ours, systemctl, unit_is_ours};
use crate::config::convert::{Conversion, Report, What, moved_path};
use crate::config::{self, ConfigError};
use crate::lane::{self as embedded, Removal};
use crate::operation::Refusal;

/// The cargo lane's systemd user units, by file name, from `contrib/cargo-lane/systemd`. The
/// services' `@PREFIX@` and `@PATH@` are filled in when install writes them.
pub const UNITS: [(&str, &str); 4] = [
    ("cargo-lane.slice", include_str!("../../contrib/cargo-lane/systemd/cargo-lane.slice")),
    ("cargo-lane-sccache.service", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-sccache.service")),
    ("cargo-lane-golden.service", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-golden.service")),
    ("cargo-lane-golden.timer", include_str!("../../contrib/cargo-lane/systemd/cargo-lane-golden.timer")),
];
/// The units of an earlier lane that this one no longer has: the cargo-lane pool's reaper, whose
/// work `drawbar-pool-reap.timer` does now that the lane's slots are the pool's (ADR 0045).
pub const RETIRED: [&str; 2] = ["cargo-lane-pool.service", "cargo-lane-pool.timer"];
/// The slice's drop-in that caps its CPU at half the CPUs, relative to the unit directory.
pub const DROP_IN: &str = "cargo-lane.slice.d/50-cargo-lane-cpu.conf";
/// The timers uninstall disables and stops.
pub const TIMERS: [&str; 1] = ["cargo-lane-golden.timer"];
/// The services uninstall stops: a golden refresh and the sccache server.
pub const SERVICES: [&str; 2] = ["cargo-lane-golden.service", "cargo-lane-sccache.service"];
/// The file `contrib/cargo-lane/install.sh` wrote in the directory it installed the lane to.
pub const LEGACY_MARKER: &str = ".cargo-lane-install";
/// Where `contrib/cargo-lane/install.sh` installed the lane unless told otherwise, relative to the
/// home directory.
pub const LEGACY_DIR: &str = ".local/opt/cargo-lane";
/// The directory in the displaced directory that keeps the unit files install replaced.
pub const DISPLACED_UNITS: &str = "units";
const HEADER_REST: &str = " drawbar install writes this file for the cargo lane, and drawbar uninstall removes it.\n";
const TEMPLATE_EXEC: &str = "\"@PREFIX@/bin/cargo-lane\"";
const LINKED_EXEC: &str = "%h/.local/bin/cargo-lane";
const SERVICE_PATH: [&str; 5] = ["%h/.local/bin", "%h/.cargo/bin", "/usr/local/bin", "/usr/bin", "/bin"];

/// What install does with the lane, decided before it changes anything.
pub(super) struct Plan {
    step: Step,
    /// cargo-lane's old config, which moves into drawbar's config file.
    moving: Option<Move>,
    /// Whether the lane's links are drawbar's after install, so the new binary runs as `cargo`.
    linked: bool,
    /// The lane's scripts an update links because the release it came from had none of the name.
    missing: Vec<&'static str>,
}

enum Step {
    /// Nothing, with the line to print, if any.
    Leave(Option<String>),
    /// Remove the lane, which the config switched off.
    Remove,
    /// Put the lane in place, or carry the one in place.
    Install(Lane),
}

/// The lane install puts in place: these links, found as these slots, and these unit files, with
/// the retired units it takes away.
struct Lane {
    links: Vec<(&'static str, Slot)>,
    files: Vec<UnitFile>,
    retired: Vec<Retired>,
    /// The directory of the lane `contrib/cargo-lane/install.sh` installed, which install takes over.
    legacy: Option<PathBuf>,
    /// Whether install only carries the lane in place, as `--refresh-units` does.
    carry: bool,
}

/// One unit file install writes, and where the file it replaces waits, if it replaces one.
struct UnitFile {
    path: PathBuf,
    contents: String,
    aside: Option<PathBuf>,
}

/// One of [`RETIRED`] that install stops and takes away, and where it waits when `install.sh` wrote
/// it. A timer whose earlier file waits in the displaced directory stays enabled, so it runs again
/// once uninstall puts that file back.
struct Retired {
    name: &'static str,
    path: PathBuf,
    aside: Option<PathBuf>,
}

/// Decides what install does with the lane. It reads, and asks systemd what it loads, but changes
/// nothing.
///
/// # Errors
///
/// The error from reading an entry install would replace, or why cargo-lane's old config cannot
/// move.
pub(super) fn plan(layout: &Layout, options: &Options) -> Result<Plan, String> {
    let nothing = Plan { step: Step::Leave(None), moving: None, linked: false, missing: Vec::new() };
    if !cfg!(target_os = "linux") {
        return Ok(nothing);
    }
    let settings = config::load_at(&layout.config, |line| eprintln!("{line}"));
    let linked = linked(layout)?;
    let mut missing = Vec::new();
    let step =
        if !settings.lane.enabled {
            if options.refresh_units {
                Step::Leave(linked.then(|| {
                    format!("kept the cargo lane until drawbar install removes it, as {}", switched_off(layout))
                }))
            } else if installed(layout)? {
                Step::Remove
            } else {
                Step::Leave(Some(format!("left the cargo lane off: {}", switched_off(layout))))
            }
        } else {
            match legacy_install(layout) {
                None if options.refresh_units => {
                    if linked {
                        missing.extend(
                            embedded::SCRIPTS
                                .into_iter()
                                .filter(|name| matches!(classify(layout, name), Ok(Slot::Missing))),
                        );
                    }
                    carry(layout, linked)?
                }
                legacy => put(layout, options, legacy.as_deref())?,
            }
        };
    let linked = match &step {
        Step::Install(_) => true,
        Step::Remove => false,
        Step::Leave(_) => linked,
    };
    let retry = if options.refresh_units { "drawbar update" } else { "drawbar install" };
    let moving = if linked { pending_move(layout, retry)? } else { None };
    Ok(Plan { step, moving, linked, missing })
}

/// [`Step`] for `--refresh-units` where `contrib/cargo-lane/install.sh` installed no lane: rewrite
/// each lane unit drawbar wrote that differs from this binary's, and add no unit. systemd reloads
/// when a unit was rewritten, or when it reports that a unit changed since it last loaded it, as
/// after a reload that failed.
fn carry(layout: &Layout, linked: bool) -> Result<Step, String> {
    let mut ours = Vec::new();
    let mut stale = Vec::new();
    for (path, contents) in files(layout, &search_path()) {
        let read = |err: io::Error| format!("cannot read {}: {err}", path.display());
        if unit_is_ours(&path).map_err(read)? != Some(true) {
            continue;
        }
        ours.push(path.strip_prefix(&layout.units).unwrap_or(&path).to_string_lossy().into_owned());
        if fs::read(&path).map_err(read)? != contents.as_bytes() {
            stale.push(UnitFile { path, contents, aside: None });
        }
    }
    let retired = retirements(layout, None)?;
    if ours.is_empty() && retired.is_empty() {
        return Ok(Step::Leave((!linked).then(|| {
            "the cargo lane is not installed, and an update adds none; run drawbar install to add it".to_owned()
        })));
    }
    let names: Vec<&str> = UNITS.iter().map(|(name, _)| *name).filter(|name| ours.iter().any(|o| o == name)).collect();
    if stale.is_empty() && retired.is_empty() && !reload_wanted(layout, &names) {
        return Ok(Step::Leave(None));
    }
    if let Err(err) = systemctl(layout, &["show-environment"], Stdio::null()) {
        return Ok(Step::Leave(Some(format!(
            "left the cargo lane's units as they are: the systemd user manager is not reachable ({err}); run drawbar \
             update again where it is"
        ))));
    }
    Ok(Step::Install(Lane { links: Vec::new(), files: stale, retired, legacy: None, carry: true }))
}

/// Whether systemd reports that a unit file of `names` changed since it last loaded it.
fn reload_wanted(layout: &Layout, names: &[&str]) -> bool {
    if names.is_empty() {
        return false;
    }
    let out = std::process::Command::new(&layout.systemctl)
        .args(["--user", "show", "-p", "NeedDaemonReload", "--"])
        .args(names)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    out.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).lines().any(|line| line.trim() == "NeedDaemonReload=yes"))
}

/// [`Step`] that puts the whole lane in place, taking over the one in `legacy`.
fn put(layout: &Layout, options: &Options, legacy: Option<&Path>) -> Result<Step, String> {
    let leave =
        |why: String| -> Result<Step, String> { Ok(Step::Leave(Some(format!("left the cargo lane off: {why}")))) };
    let mut units = Vec::new();
    for (path, contents) in files(layout, &search_path()) {
        let aside = match unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? {
            None | Some(true) => None,
            Some(false) if legacy.is_some_and(|dir| written_by(dir, layout, &path)) => {
                let aside = displaced_unit(layout, &path);
                if aside.symlink_metadata().is_ok() && !super::same_file(&path, &aside) {
                    return leave(format!("{} already holds a replaced unit; move it away first", aside.display()));
                }
                Some(aside)
            }
            Some(false) => {
                return leave(format!(
                    "{} is not drawbar's; move it away and run drawbar install again",
                    path.display()
                ));
            }
        };
        units.push(UnitFile { path, contents, aside });
    }
    let retired = retirements(layout, legacy)?;
    for Retired { path, aside, .. } in &retired {
        if let Some(aside) =
            aside.as_ref().filter(|aside| aside.symlink_metadata().is_ok() && !super::same_file(path, aside))
        {
            return leave(format!("{} already holds a replaced unit; move it away first", aside.display()));
        }
    }
    let mut took = units.iter().any(|unit| unit.aside.is_some()) || retired.iter().any(|r| r.aside.is_some());
    if took {
        let displaced = layout.displaced.ancestors().find(|dir| dir.exists()).unwrap_or(&layout.displaced);
        let device = |dir: &Path| fs::metadata(dir).map(|meta| meta.dev()).ok();
        if device(&layout.units) != device(displaced) {
            return leave(format!(
                "{} and {} are on different filesystems, so drawbar cannot keep the units it replaces for uninstall \
                 to put back",
                layout.units.display(),
                layout.displaced.display()
            ));
        }
    }
    if let Some(dir) = legacy {
        let ours = fs::canonicalize(&layout.bin).unwrap_or_else(|_| layout.bin.clone());
        for bin in units.iter().filter(|unit| unit.aside.is_some()).filter_map(|unit| legacy_bin(&unit.path)) {
            if fs::canonicalize(&bin).unwrap_or_else(|_| bin.clone()) == ours {
                continue;
            }
            let running = embedded::SCRIPTS.into_iter().map(|name| bin.join(name));
            if let Some(link) =
                running.zip(embedded::SCRIPTS).find(|(link, name)| legacy_dir_of(link, name).as_deref() == Some(dir))
            {
                return leave(format!(
                    "{} still runs the lane install.sh installed in {}; remove its links from {} and run drawbar \
                     install again",
                    link.0.display(),
                    dir.display(),
                    bin.display()
                ));
            }
        }
    }
    let mut links = Vec::new();
    for name in embedded::SCRIPTS {
        let link = layout.bin.join(name);
        let slot = classify(layout, name).map_err(|err| format!("cannot read {}: {err}", link.display()))?;
        let theirs = legacy.is_some_and(|dir| legacy_dir_of(&link, name).as_deref() == Some(dir));
        took |= theirs;
        let aside = layout.displaced.join(name);
        match slot {
            Slot::Missing | Slot::Ours => {}
            Slot::Directory => return leave(format!("{} is a directory", link.display())),
            Slot::Legacy | Slot::Foreign if !theirs && !options.force => {
                return leave(format!(
                    "{} is not drawbar's; pass --force to replace it (uninstall puts it back)",
                    link.display()
                ));
            }
            Slot::Legacy | Slot::Foreign if aside.symlink_metadata().is_ok() && !super::same_file(&link, &aside) => {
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
    let legacy = legacy.filter(|_| took).map(Path::to_owned);
    Ok(Step::Install(Lane { links, files: units, retired, legacy, carry: false }))
}

/// The [`RETIRED`] units install takes away: each one drawbar wrote, and each one
/// `contrib/cargo-lane/install.sh` wrote from `legacy`, which waits in the displaced directory. It
/// says which ones it leaves, since drawbar did not write them.
fn retirements(layout: &Layout, legacy: Option<&Path>) -> Result<Vec<Retired>, String> {
    let mut out = Vec::new();
    for name in RETIRED {
        let path = layout.units.join(name);
        let aside = match unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? {
            None => continue,
            Some(true) => None,
            Some(false) if legacy.is_some_and(|dir| written_by(dir, layout, &path)) => {
                Some(displaced_unit(layout, &path))
            }
            Some(false) => {
                println!(
                    "drawbar: left {} where it is: drawbar did not write it; drawbar-pool-reap.timer reaps the cargo \
                     lane's sandboxes now, so disable it and remove it",
                    path.display()
                );
                continue;
            }
        };
        out.push(Retired { name, path, aside });
    }
    Ok(out)
}

/// Puts in place what has to be there before install swaps the binary: this binary's lane
/// directory, and cargo-lane's old config's keys in drawbar's config file. The old file keeps its
/// name until [`apply`].
///
/// # Errors
///
/// A message naming the step that failed.
pub(super) fn prepare(layout: &Layout, plan: &Plan) -> Result<(), String> {
    if plan.linked {
        let dir = layout.lane.join(embedded::dir_name());
        let wrote = embedded::ensure(&layout.lane, &dir)
            .map_err(|err| format!("cannot write the cargo lane to {}: {err}", dir.display()))?;
        if wrote {
            println!("drawbar: wrote the cargo lane to {}", dir.display());
        } else if matches!(plan.step, Step::Install(_)) {
            println!("drawbar: the cargo lane is already in {}", dir.display());
        }
    }
    let Some(Move { old, new, readers, conversion, .. }) = &plan.moving else { return Ok(()) };
    let (old_shown, new_shown) = (old.display(), new.display());
    if let Some(text) = &conversion.text {
        write_config(new, text, *readers).map_err(|err| {
            format!("left {old_shown} where it is: cannot write {new_shown}: {err}; run drawbar install again")
        })?;
    }
    println!("drawbar: moved cargo-lane's config from {old_shown} into {new_shown}:");
    for report in &conversion.reports {
        for line in describe(report, &new_shown.to_string()) {
            println!("drawbar:   {line}");
        }
    }
    Ok(())
}

/// Carries out `plan`, after [`prepare`] and the binary's swap.
///
/// # Errors
///
/// A message naming the step that failed.
pub(super) fn apply(layout: &Layout, plan: Plan) -> Result<(), String> {
    let Plan { step, moving, linked, missing } = plan;
    match step {
        Step::Leave(None) => {}
        Step::Leave(Some(line)) => println!("drawbar: {line}"),
        Step::Remove => {
            println!("drawbar: removing the cargo lane: {}", switched_off(layout));
            let mut failures: Vec<String> = remove_units(layout).err().into_iter().collect();
            if units_left(layout) {
                println!("drawbar: kept the cargo lane's links while its units are installed");
            } else {
                failures.extend(embedded::SCRIPTS.iter().filter_map(|name| super::remove_link(layout, name).err()));
                failures.extend(remove_dirs(layout).err());
                failures.extend(restore_config(layout).err());
            }
            return if failures.is_empty() { Ok(()) } else { Err(failures.join("; ")) };
        }
        Step::Install(lane) => install(layout, lane)?,
    }
    if !linked {
        return Ok(());
    }
    for name in missing {
        super::link(layout, name, Slot::Missing)?;
    }
    report(embedded::remove_unused(&layout.lane, Some(&embedded::dir_name()))?);
    rename_config(layout, moving)
}

fn install(layout: &Layout, lane: Lane) -> Result<(), String> {
    let files = lane.files.iter().filter_map(|f| Some((f.path.as_path(), f.aside.as_deref()?)));
    let retired = lane.retired.iter().filter_map(|r| Some((r.path.as_path(), r.aside.as_deref()?)));
    keep_aside(layout, files.chain(retired))?;
    for (name, slot) in &lane.links {
        super::link(layout, name, *slot)?;
    }
    for UnitFile { path, contents, aside } in &lane.files {
        let fail = |err: io::Error| format!("cannot write {}: {err}", path.display());
        fs::create_dir_all(path.parent().unwrap_or(&layout.units)).map_err(fail)?;
        super::write_atomic(path, contents.as_bytes()).map_err(fail)?;
        match aside {
            Some(aside) => println!("drawbar: wrote {} and moved the old one to {}", path.display(), aside.display()),
            None => println!("drawbar: wrote {}", path.display()),
        }
    }
    retire(layout, &lane.retired)?;
    systemctl(layout, &["daemon-reload"], Stdio::inherit()).map_err(|err| {
        format!("{err}; the cargo lane's units are in {}, and drawbar uninstall removes them", layout.units.display())
    })?;
    if lane.carry {
        println!("drawbar: refreshed the cargo lane's units");
        return Ok(());
    }
    if let Some(dir) = &lane.legacy {
        println!(
            "drawbar: took over the cargo lane that contrib/cargo-lane/install.sh installed in {0}: its links and \
             units are drawbar's now; {0} stays where it is, and drawbar uninstall puts the old lane back from it, so \
             keep it while you may uninstall",
            dir.display()
        );
        for left in other_drop_ins(layout) {
            println!("drawbar: left {} where it is: drawbar did not write it", left.display());
        }
    }
    println!(
        "drawbar: installed the cargo lane: cargo builds, tests and lints now run in cargo-lane.slice, capped at \
         half the CPUs and half the memory; to switch it off, set enabled = false under [lane] in {} and run \
         drawbar install again",
        config_file(layout)
    );
    Ok(())
}

/// Links each unit file that install replaces or retires to its place in the displaced directory,
/// given as `(file, place)`, before anything else changes, so that one it cannot keep changes
/// nothing. A place that already is the unit file, left by an install that stopped before it wrote
/// or took away the unit, stays as it is.
fn keep_aside<'a>(layout: &Layout, files: impl IntoIterator<Item = (&'a Path, &'a Path)>) -> Result<(), String> {
    let mut made = Vec::new();
    for (path, aside) in files {
        if super::same_file(path, aside) {
            continue;
        }
        let linked =
            fs::create_dir_all(aside.parent().unwrap_or(&layout.displaced)).and_then(|()| fs::hard_link(path, aside));
        if let Err(err) = linked {
            for made in made {
                let _ = fs::remove_file(made);
            }
            return Err(format!("cannot move {} aside to {}: {err}", path.display(), aside.display()));
        }
        made.push(aside);
    }
    Ok(())
}

/// Stops the retired units systemd loads from the unit directory, disabling each timer unless an
/// earlier file of it waits in the displaced directory, then takes their files away.
fn retire(layout: &Layout, retired: &[Retired]) -> Result<(), String> {
    if retired.is_empty() {
        return Ok(());
    }
    let kept =
        |err: String| format!("{err}; left the cargo lane's retired units in place, so run drawbar install again");
    let mut live: Vec<&Retired> = retired.iter().collect();
    let names: Vec<&str> = retired.iter().map(|r| r.name).collect();
    for Loaded { name, fragment, .. } in fragments(layout, &names).map_err(kept)? {
        if !loads_ours(layout, &name, fragment.as_deref()) {
            println!("drawbar: left {name} running: systemd loads it from {}", fragment.unwrap_or_default().display());
            live.retain(|r| r.name != name);
        }
    }
    let waits = |r: &Retired| r.aside.is_some() || displaced_unit(layout, &r.path).symlink_metadata().is_ok();
    let disable: Vec<&str> = live.iter().filter(|r| r.name.ends_with(".timer") && !waits(r)).map(|r| r.name).collect();
    let stop: Vec<&str> = live.iter().filter(|r| !disable.contains(&r.name)).map(|r| r.name).collect();
    if !disable.is_empty() {
        let args: Vec<&str> = ["disable", "--now"].into_iter().chain(disable.iter().copied()).collect();
        systemctl(layout, &args, Stdio::inherit()).map_err(kept)?;
    }
    if !stop.is_empty() {
        let args: Vec<&str> = ["stop"].into_iter().chain(stop.iter().copied()).collect();
        systemctl(layout, &args, Stdio::inherit()).map_err(kept)?;
    }
    for Retired { path, aside, .. } in retired {
        fs::remove_file(path).map_err(|err| format!("cannot remove {}: {err}", path.display()))?;
        match aside {
            Some(aside) => println!("drawbar: moved {} to {}", path.display(), aside.display()),
            None => println!("drawbar: removed {}", path.display()),
        }
    }
    println!("drawbar: took away the cargo lane's own pool reaper: drawbar-pool-reap.timer reaps its sandboxes now");
    Ok(())
}

/// Whether any of the lane's links in `~/.local/bin` is drawbar's.
fn linked(layout: &Layout) -> Result<bool, String> {
    for name in embedded::SCRIPTS {
        let link = layout.bin.join(name);
        if classify(layout, name).map_err(|err| format!("cannot read {}: {err}", link.display()))? == Slot::Ours {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether install keeps a unit file it replaced, or a link into a lane
/// `contrib/cargo-lane/install.sh` installed, for uninstall to put back. A kept entry that still is
/// the file in its place was set aside by an install that stopped before replacing it, and does not
/// count.
#[must_use]
pub fn took_over(layout: &Layout) -> bool {
    let kept = |live: &Path, aside: &Path| aside.symlink_metadata().is_ok() && !super::same_file(live, aside);
    unit_paths(layout).any(|path| kept(&path, &displaced_unit(layout, &path)))
        || embedded::SCRIPTS.into_iter().any(|name| {
            let aside = layout.displaced.join(name);
            legacy_dir_of(&aside, name).is_some() && kept(&layout.bin.join(name), &aside)
        })
}

/// Whether the lane is installed: one of its links, or one of its units, is drawbar's.
#[must_use]
pub fn lane_installed(layout: &Layout) -> bool {
    linked(layout).unwrap_or(false) || units_left(layout)
}

/// The directory of a lane `contrib/cargo-lane/install.sh` installed that is still in place: the
/// marked directory one of the lane's links resolves into, else the marked [`LEGACY_DIR`] while a
/// lane unit drawbar did not write is there.
#[must_use]
pub fn legacy_install(layout: &Layout) -> Option<PathBuf> {
    let linked = embedded::SCRIPTS.into_iter().find_map(|name| legacy_dir_of(&layout.bin.join(name), name));
    linked.or_else(|| {
        let theirs = unit_paths(layout).any(|path| unit_is_ours(&path).ok().flatten() == Some(false));
        theirs.then(|| fs::canonicalize(layout.home.join(LEGACY_DIR)).ok().filter(|dir| marked(dir))).flatten()
    })
}

/// The marked directory the symlink `link` resolves into, when the filesystem resolves it to the
/// regular file `bin/<name>` there.
fn legacy_dir_of(link: &Path, name: &str) -> Option<PathBuf> {
    if !link.symlink_metadata().ok()?.file_type().is_symlink() {
        return None;
    }
    let target = fs::canonicalize(link).ok()?;
    let bin = target.parent()?;
    let dir = bin.parent()?;
    let shaped = target.file_name()? == name && bin.file_name()? == "bin" && target.is_file();
    (shaped && marked(dir)).then(|| dir.to_owned())
}

/// Whether `contrib/cargo-lane/install.sh`, installing the lane to `dir`, wrote the regular file at
/// `path` in the unit directory: the CPU drop-in as it wrote it for some CPU count, half a CPU each,
/// a timer or the slice as its copy in `dir/systemd`, and a service as that copy with `@PREFIX@`
/// filled in and `@PATH@` as [`built_path`] says it built it.
fn written_by(dir: &Path, layout: &Layout, path: &Path) -> bool {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let (Some(rel), Ok(contents)) = (path.strip_prefix(&layout.units).ok(), fs::read_to_string(path)) else {
        return false;
    };
    if rel == Path::new(DROP_IN) {
        let quota = contents.strip_prefix("[Slice]\nCPUQuota=").and_then(|rest| rest.strip_suffix("%\n"));
        let digits = quota.filter(|n| !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()));
        return digits.and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n > 0 && n % 50 == 0);
    }
    let Ok(template) = fs::read_to_string(dir.join("systemd").join(rel)) else { return false };
    if rel.extension() != Some(OsStr::new("service")) {
        return contents == template;
    }
    let service = template.trim_end_matches('\n').replace("@PREFIX@", &dir.to_string_lossy().replace('%', "%%"));
    match service.split_once("@PATH@") {
        Some((head, tail)) => {
            contents.strip_prefix(head).and_then(|rest| rest.strip_suffix(&format!("{tail}\n"))).is_some_and(built_path)
        }
        None => contents == format!("{service}\n"),
    }
}

/// Whether `contrib/cargo-lane/install.sh` could have built `path` for its services: its `--bin`,
/// then maybe the directory `boat` was in, then [`SERVICE_PATH`], then maybe the directory
/// `sccache` was in, each once and in that order, every directory of its own absolute and in the
/// normal form `realpath -m` gives for `--bin` and `pwd` for the others, which may keep a leading
/// `//`, with `%` doubled and none of `"`, `\`, `:` or a control character in it.
fn built_path(path: &str) -> bool {
    let own = |dir: &str, from_pwd: bool| {
        let rest =
            dir.strip_prefix("//").filter(|rest| from_pwd && !rest.starts_with('/')).or_else(|| dir.strip_prefix('/'));
        rest.is_some_and(|rest| rest.is_empty() || rest.split('/').all(|part| !matches!(part, "" | "." | "..")))
            && !dir.split("%%").any(|part| part.contains('%'))
            && !dir.contains(|c: char| c == '"' || c == '\\' || c.is_control())
    };
    let dirs: Vec<&str> = path.split(':').collect();
    let Some(bin) = dirs.first().copied().filter(|dir| own(dir, false)) else { return false };
    let boat = [None, dirs.get(1).copied().filter(|dir| own(dir, true))];
    let sccache = [None, dirs.last().copied().filter(|dir| own(dir, true))];
    boat.iter().any(|boat| {
        sccache.iter().any(|sccache| {
            let mut built: Vec<&str> = Vec::new();
            for dir in iter::once(bin).chain(*boat).chain(SERVICE_PATH).chain(*sccache) {
                if !built.contains(&dir) {
                    built.push(dir);
                }
            }
            built == dirs
        })
    })
}

/// The `--bin` `contrib/cargo-lane/install.sh` put first in the `PATH` of the service at `path`.
fn legacy_bin(path: &Path) -> Option<PathBuf> {
    let contents = fs::read_to_string(path).ok()?;
    let dirs = contents.lines().find_map(|line| line.strip_prefix("Environment=\"PATH="))?;
    Some(PathBuf::from(dirs.split(':').next()?.replace("%%", "%")))
}

/// The lane's unit files drawbar wrote that differ from this binary's, which [`carry`] rewrites.
///
/// # Errors
///
/// A line naming a unit file that cannot be read.
pub fn stale(layout: &Layout) -> Result<Vec<&'static str>, String> {
    let names = UNITS.iter().map(|(name, _)| *name).chain([DROP_IN]);
    let mut stale = Vec::new();
    for (name, (path, contents)) in names.zip(files(layout, &search_path())) {
        let read = |err: io::Error| format!("cannot read {}: {err}", path.display());
        if unit_is_ours(&path).map_err(read)? == Some(true) && fs::read(&path).map_err(read)? != contents.as_bytes() {
            stale.push(name);
        }
    }
    Ok(stale)
}

fn marked(dir: &Path) -> bool {
    dir.join(LEGACY_MARKER).symlink_metadata().is_ok_and(|meta| meta.is_file())
}

/// Where the unit file at `path`, in the unit directory, waits once install replaced it.
fn displaced_unit(layout: &Layout, path: &Path) -> PathBuf {
    let rel = path.strip_prefix(&layout.units).unwrap_or(path);
    layout.displaced.join(DISPLACED_UNITS).join(rel)
}

/// The slice's drop-ins other than [`DROP_IN`], which install leaves where they are.
fn other_drop_ins(layout: &Layout) -> Vec<PathBuf> {
    let ours = layout.units.join(DROP_IN);
    let Some(dir) = ours.parent() else { return Vec::new() };
    let mut out: Vec<PathBuf> =
        fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|p| *p != ours).collect();
    out.sort();
    out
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
    UNITS.iter().map(|(name, _)| *name).chain(RETIRED).chain([DROP_IN]).map(|name| layout.units.join(name))
}

/// Disables and stops the lane's timers, stops its golden and sccache services, then removes every
/// lane unit file drawbar wrote and reloads systemd. A unit file install took over is put back in
/// its place instead, a retired one included, and its timer is left as it is, so it runs the old
/// lane's service once systemd reloads. A retired timer install stopped starts again when it is
/// still enabled. A unit systemd loads from another file is left running. When disabling or
/// stopping fails, the unit files stay, so uninstall can stop them later.
///
/// # Errors
///
/// A message naming the step that failed.
pub(super) fn remove_units(layout: &Layout) -> Result<(), String> {
    for path in unit_paths(layout) {
        let aside = displaced_unit(layout, &path);
        if super::same_file(&path, &aside) {
            fs::remove_file(&aside).map_err(|err| format!("cannot remove {}: {err}", aside.display()))?;
            println!("drawbar: removed {}, which an install that stopped set aside", aside.display());
        }
    }
    let mut ours = Vec::new();
    for path in unit_paths(layout) {
        match unit_is_ours(&path).map_err(|err| format!("cannot read {}: {err}", path.display()))? {
            Some(true) => ours.push(path),
            Some(false) => println!("drawbar: left {} alone: drawbar did not write it", path.display()),
            None => {}
        }
    }
    let restore: Vec<PathBuf> = RETIRED
        .iter()
        .map(|name| layout.units.join(name))
        .filter(|path| path.symlink_metadata().is_err() && displaced_unit(layout, path).symlink_metadata().is_ok())
        .collect();
    let aside = layout.displaced.join(DISPLACED_UNITS);
    let slice_dir = |dir: &Path| dir.join(DROP_IN).parent().map(Path::to_path_buf);
    if ours.is_empty() && restore.is_empty() {
        return remove_empty([slice_dir(&aside), Some(aside.clone())].into_iter().flatten());
    }
    let kept = |err: String| {
        format!("{err}; kept the cargo lane's units in {} so uninstall can stop them later", layout.units.display())
    };
    let replaced = |name: &str| displaced_unit(layout, &layout.units.join(name)).symlink_metadata().is_ok();
    let mut running: Vec<&str> = TIMERS
        .iter()
        .chain(&SERVICES)
        .chain(&RETIRED)
        .copied()
        .filter(|name| ours.contains(&layout.units.join(name)))
        .collect();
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
    let (timers, services): (Vec<&str>, Vec<&str>) = running.into_iter().partition(|name| name.ends_with(".timer"));
    let timers: Vec<&str> = timers.into_iter().filter(|name| !replaced(name)).collect();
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
        let aside = displaced_unit(layout, &path);
        if aside.symlink_metadata().is_ok() {
            fs::rename(&aside, &path).map_err(|err| format!("cannot put back {}: {err}", path.display()))?;
            println!("drawbar: put back the {} that install replaced", path.display());
        } else {
            fs::remove_file(&path).map_err(|err| format!("cannot remove {}: {err}", path.display()))?;
            println!("drawbar: removed {}", path.display());
        }
    }
    let wants = layout.units.join("timers.target.wants");
    let enabled: Vec<&str> = RETIRED
        .into_iter()
        .filter(|name| name.ends_with(".timer") && restore.contains(&layout.units.join(name)))
        .filter(|name| wants.join(name).symlink_metadata().is_ok())
        .collect();
    for path in restore {
        fs::rename(displaced_unit(layout, &path), &path)
            .map_err(|err| format!("cannot put back {}: {err}", path.display()))?;
        println!("drawbar: put back the {} that install took away", path.display());
    }
    remove_empty([slice_dir(&layout.units), slice_dir(&aside), Some(aside.clone())].into_iter().flatten())?;
    systemctl(layout, &["daemon-reload"], Stdio::inherit()).map_err(|err| {
        format!("{err}; the cargo lane's units are stopped and removed, so run `systemctl --user daemon-reload`")
    })?;
    if enabled.is_empty() {
        return Ok(());
    }
    let args: Vec<&str> = ["start"].into_iter().chain(enabled.iter().copied()).collect();
    systemctl(layout, &args, Stdio::inherit())
        .map_err(|err| format!("{err}; run `systemctl --user start {}` to start it again", enabled.join(" ")))?;
    println!("drawbar: started {} again", enabled.join(" and "));
    Ok(())
}

fn remove_empty(dirs: impl IntoIterator<Item = PathBuf>) -> Result<(), String> {
    for dir in dirs {
        match fs::remove_dir(&dir) {
            Err(err) if !matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty) => {
                return Err(format!("cannot remove {}: {err}", dir.display()));
            }
            _ => {}
        }
    }
    Ok(())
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

/// cargo-lane's old config, waiting to move into drawbar's config file.
struct Move {
    old: PathBuf,
    moved: PathBuf,
    new: PathBuf,
    readers: Readers,
    conversion: Conversion,
}

/// Who may read cargo-lane's old config: its permission bits and its group.
#[derive(Clone, Copy)]
struct Readers {
    mode: u32,
    gid: u32,
}

/// The move [`prepare`] and [`apply`] make, worked out without changing anything: `None` when there
/// is no old file, or drawbar moved one before. `retry` names the command to run again.
///
/// # Errors
///
/// Why the old file cannot move: it or drawbar's config file cannot be read, drawbar ignores its
/// config file, or the moved keys would take that file past [`config::MAX_CONFIG_BYTES`].
fn pending_move(layout: &Layout, retry: &str) -> Result<Option<Move>, String> {
    let (Some(old), Some(new)) = (layout.config.old_lane_file(), layout.config.file.clone()) else { return Ok(None) };
    let left = |why: String| format!("left {} where it is: {why}", old.display());
    let old_meta = match old.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(None),
        Err(err) => return Err(left(format!("cannot read {}: {err}; run {retry} again", old.display()))),
    };
    let moved = moved_path(&old);
    if moved.symlink_metadata().is_ok() {
        return Ok(None);
    }
    let read = |path: &Path| config::read_text(path).map_err(|err| format!("{}: {err}", path.display()));
    let (old_text, current) = match read(&old).and_then(|text| Ok((text, read(&new)?))) {
        Ok((Some(text), current)) => (text, current),
        Ok((None, _)) => return Ok(None),
        Err(err) => return Err(left(format!("cannot read {err}; run {retry} again"))),
    };
    let conversion = config::convert::convert(&old_text, current.as_deref(), layout.config.home.as_deref()).map_err(
        |err| match err {
            ConfigError::TooLarge => left(format!(
                "its keys would take {} past {} bytes, which drawbar ignores; shorten one of them and run {retry} \
                 again",
                new.display(),
                config::MAX_CONFIG_BYTES
            )),
            err => left(format!("drawbar ignores {} ({err}); fix it and run {retry} again", new.display())),
        },
    )?;
    let meta = fs::metadata(&old).unwrap_or(old_meta);
    let readers = Readers { mode: meta.permissions().mode() & 0o777 & reach(&old, &new, meta.gid()), gid: meta.gid() };
    Ok(Some(Move { old, moved, new, readers, conversion }))
}

/// The permission bits that the directories on the way to `old`, and not on the way to `new`, let
/// through to the old file's group `gid` and to everyone else: a directory those readers cannot
/// search keeps the old file from them, whatever its own bits say.
fn reach(old: &Path, new: &Path, gid: u32) -> u32 {
    let Ok(old) = fs::canonicalize(old) else { return 0o700 };
    let new = fs::canonicalize(new).unwrap_or_else(|_| new.to_owned());
    let shared: Vec<PathBuf> = new
        .ancestors()
        .skip(1)
        .find_map(|dir| fs::canonicalize(dir).ok())
        .map(|dir| dir.ancestors().map(Path::to_path_buf).collect())
        .unwrap_or_default();
    let mut mask = 0o777;
    for dir in old.ancestors().skip(1).take_while(|dir| !shared.iter().any(|seen| seen == dir)) {
        let Ok(meta) = fs::metadata(dir) else { return 0o700 };
        let (mode, ours) = (meta.mode(), meta.gid() == gid);
        if mode & 0o010 == 0 || !(ours || mode & 0o001 != 0) {
            mask &= !0o070;
        }
        if mode & 0o001 == 0 || !(ours || mode & 0o010 != 0) {
            mask &= !0o007;
        }
    }
    mask
}

/// Renames cargo-lane's old config once [`prepare`] moved its keys, so nothing reads it again.
fn rename_config(layout: &Layout, moving: Option<Move>) -> Result<(), String> {
    let Some(Move { old, moved, new, .. }) = moving else {
        if let (Some(old), Some(new)) = (layout.config.old_lane_file(), layout.config.file.as_deref()) {
            let moved = moved_path(&old);
            if old.symlink_metadata().is_ok() && moved.symlink_metadata().is_ok() {
                println!(
                    "drawbar: left {0} alone: drawbar moved cargo-lane's config into {1} before, as {2} shows; move any \
                     key you still want into {1} by hand, then remove {0}",
                    old.display(),
                    new.display(),
                    moved.display()
                );
            }
        }
        return Ok(());
    };
    let (old_shown, new_shown) = (old.display(), new.display());
    fs::rename(&old, &moved).map_err(|err| {
        format!(
            "cannot rename {old_shown} to {}: {err}; {new_shown} holds its keys now, so run drawbar install again \
             or remove {old_shown}",
            moved.display()
        )
    })?;
    println!(
        "drawbar: renamed {old_shown} to {}: the cargo lane reads [lane.cargo] and [pool] in {new_shown}, and nothing \
         reads the old file",
        moved.display()
    );
    Ok(())
}

/// Gives cargo-lane's old config back its name once the lane's links are gone, so a lane
/// `contrib/cargo-lane/install.sh` installed reads it again. The keys install moved stay in
/// drawbar's config file.
///
/// # Errors
///
/// The error from renaming the file.
pub(super) fn restore_config(layout: &Layout) -> Result<(), String> {
    let Some(old) = layout.config.old_lane_file() else { return Ok(()) };
    let moved = moved_path(&old);
    if old.symlink_metadata().is_ok() || moved.symlink_metadata().is_err() || linked(layout)? {
        return Ok(());
    }
    fs::rename(&moved, &old)
        .map_err(|err| format!("cannot rename {} back to {}: {err}", moved.display(), old.display()))?;
    println!("drawbar: renamed {} back to {}", moved.display(), old.display());
    Ok(())
}

fn describe(report: &Report, new: &str) -> Vec<String> {
    let name = &report.name;
    match &report.what {
        What::Moved(keys) => vec![format!("moved {name} to {}", keys.join(" and "))],
        What::Kept(key) => vec![format!("left {name} out: {new} already sets {key}")],
        What::Unknown => vec![format!("left {name} out: drawbar does not know it, and cargo-lane ignored it")],
        What::Invalid(why) => vec![format!("left {name} out: {why}")],
        What::Unread => {
            vec![format!("left {name} out: it is on the last line, which has no newline, so cargo-lane never read it")]
        }
        What::ByHand(lines) => lines
            .iter()
            .map(|(table, line)| format!("left {name} out: add `{line}` under [{table}] in {new} by hand"))
            .collect(),
    }
}

/// Replaces the file `path` resolves to with `text` through a rename, so a config file linked from
/// elsewhere stays linked. It keeps the file's permissions and group, less any group or other bit
/// the old file's `readers` lack, counting the directories that kept it private ([`reach`]), and a new file gets the old file's permissions and group. When the
/// group cannot be kept, or differs from the old file's, the file loses its group bits, so moved
/// keys are never readable by more users than before.
fn write_config(path: &Path, text: &str, readers: Readers) -> io::Result<()> {
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(err) if err.kind() == io::ErrorKind::NotFound && path.symlink_metadata().is_err() => path.to_owned(),
        Err(err) => return Err(err),
    };
    let existing = fs::metadata(&target).ok();
    let gid = existing.as_ref().map_or(readers.gid, MetadataExt::gid);
    let mode = existing.as_ref().map_or(readers.mode, |meta| meta.mode() & 0o7777 & (readers.mode | 0o7700));
    let dir = target.parent().ok_or_else(|| io::Error::other("it has no directory"))?;
    fs::create_dir_all(dir)?;
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            let _ = fchown(&file, None, Some(gid));
            let held = file.metadata()?.gid();
            let mode = if held == gid && held == readers.gid { mode } else { mode & !0o070 };
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, &target));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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

impl Plan {
    /// Adds what this plan changes to `changes` and the unit files it writes to `hash`, for
    /// `install --plan`. Returns whether systemd reloads.
    pub(super) fn describe(
        &self,
        layout: &Layout,
        refresh: bool,
        hash: &mut Sha256,
        changes: &mut Vec<String>,
    ) -> Result<bool, Refusal> {
        let unsupported = |what: &str| Refusal::new("unsupported-change", what);
        if self.moving.is_some() {
            return Err(unsupported("moving cargo-lane's old config needs `drawbar install` or `drawbar update`"));
        }
        if !self.missing.is_empty() {
            return Err(unsupported(&format!(
                "a managed update adds no link, and ~/.local/bin lacks {}; run `drawbar update`",
                self.missing.join(", ")
            )));
        }
        if self.linked {
            changes.push("Prepare the bundled build lane and preserve its policy".into());
            let old = embedded::removable(&layout.lane, Some(&embedded::dir_name()))?;
            if !old.is_empty() {
                changes.push(
                    "Remove older build lane copies from ~/.local/opt/drawbar/lane, except any a build still uses"
                        .into(),
                );
            }
            for dir in old {
                super::plan::field(hash, dir.as_os_str().as_bytes());
            }
        }
        match &self.step {
            Step::Leave(_) => {
                if !self.linked {
                    changes.push("Leave Cargo and browser routing unchanged".into());
                }
            }
            Step::Remove => return Err(unsupported("removing the cargo lane needs `drawbar install`")),
            Step::Install(lane) => {
                if lane.legacy.is_some()
                    || !lane.retired.is_empty()
                    || lane.files.iter().any(|file| file.aside.is_some())
                    || lane.links.iter().any(|(_, slot)| *slot != Slot::Missing)
                    || (refresh && !lane.carry)
                {
                    return Err(unsupported(
                        "taking over another cargo lane, or retiring its old units, needs `drawbar install`",
                    ));
                }
                for (name, _) in &lane.links {
                    changes.push(format!("Link ~/.local/bin/{name} to Drawbar"));
                }
                for file in &lane.files {
                    let name = file.path.strip_prefix(&layout.units).unwrap_or(&file.path);
                    changes.push(format!("Write user unit {}", name.display()));
                    super::plan::field(hash, file.contents.as_bytes());
                }
            }
        }
        Ok(matches!(self.step, Step::Install(_)))
    }
}
