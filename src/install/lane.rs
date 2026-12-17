//! The cargo lane's part of `drawbar install` and `drawbar uninstall` (ADR 0041).
//!
//! On Linux, with the systemd user manager reachable and `lane.enabled` not `false`, install writes
//! the lane directory ([`crate::lane`]), links each of [`crate::lane::SCRIPTS`] in `~/.local/bin` to
//! the installed copy, and writes [`UNITS`] and the slice's CPU drop-in [`DROP_IN`], each with
//! drawbar's unit header. It enables no timer and starts no unit. When an entry in its way is not
//! drawbar's, or the user manager does not answer, install leaves the lane off and says why, and
//! installs the rest. With `lane.enabled = false`, install removes a lane it installed, as
//! uninstall does. `install --refresh-units`, which `drawbar update` runs, leaves the lane alone.
//!
//! When install has put the lane in place and finds cargo-lane's old config, it moves the keys into
//! drawbar's config file ([`config::convert`]), reports each one, and renames the old file with
//! [`config::convert::MOVED_SUFFIX`], so nothing reads it again and no later install moves it
//! twice. Until then the lane reads the old file itself ([`crate::lane::run`]). When the old file
//! or drawbar's config file cannot be read, drawbar ignores its config file, or the moved keys would
//! take that file past [`config::MAX_CONFIG_BYTES`], install stops before it changes anything; when
//! writing or renaming fails, install fails. Either way the old file stays for the next install.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, fchown};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{Layout, Loaded, Options, Slot, UNIT_HEADER, classify, fragments, loads_ours, systemctl, unit_is_ours};
use crate::config::convert::{Conversion, Report, What, moved_path};
use crate::config::{self, ConfigError};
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
    pending_move(layout)?;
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
    convert_config(layout)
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

/// Moves cargo-lane's old config into drawbar's, once. Each problem is a line of output, never a
/// failed install: the old file then stays where it is, and the next install tries again.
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

/// The move [`convert_config`] makes, worked out without changing anything: `None` when there is
/// no old file, or drawbar moved one before.
///
/// # Errors
///
/// Why the old file cannot move: it or drawbar's config file cannot be read, drawbar ignores its
/// config file, or the moved keys would take that file past [`config::MAX_CONFIG_BYTES`].
fn pending_move(layout: &Layout) -> Result<Option<Move>, String> {
    let (Some(old), Some(new)) = (layout.config.old_lane_file(), layout.config.file.clone()) else { return Ok(None) };
    let left = |why: String| format!("left {} where it is: {why}", old.display());
    let old_meta = match old.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => return Ok(None),
        Err(err) => return Err(left(format!("cannot read {}: {err}; run drawbar install again", old.display()))),
    };
    let moved = moved_path(&old);
    if moved.symlink_metadata().is_ok() {
        return Ok(None);
    }
    let read = |path: &Path| config::read_text(path).map_err(|err| format!("{}: {err}", path.display()));
    let (old_text, current) = match read(&old).and_then(|text| Ok((text, read(&new)?))) {
        Ok((Some(text), current)) => (text, current),
        Ok((None, _)) => return Ok(None),
        Err(err) => return Err(left(format!("cannot read {err}; run drawbar install again"))),
    };
    let conversion = config::convert::convert(&old_text, current.as_deref(), layout.config.home.as_deref()).map_err(
        |err| match err {
            ConfigError::TooLarge => left(format!(
                "its keys would take {} past {} bytes, which drawbar ignores; shorten one of them and run drawbar \
                 install again",
                new.display(),
                config::MAX_CONFIG_BYTES
            )),
            err => left(format!("drawbar ignores {} ({err}); fix it and run drawbar install again", new.display())),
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

fn convert_config(layout: &Layout) -> Result<(), String> {
    let say = |line: String| println!("drawbar: {line}");
    if let (Some(old), Some(new)) = (layout.config.old_lane_file(), layout.config.file.as_deref()) {
        let moved = moved_path(&old);
        if old.symlink_metadata().is_ok() && moved.symlink_metadata().is_ok() {
            say(format!(
                "left {0} alone: drawbar moved cargo-lane's config into {1} before, as {2} shows; move any key you \
                 still want into {1} by hand, then remove {0}",
                old.display(),
                new.display(),
                moved.display()
            ));
            return Ok(());
        }
    }
    let Some(Move { old, moved, new, readers, conversion }) = pending_move(layout)? else { return Ok(()) };
    let (old_shown, new_shown) = (old.display(), new.display());
    if let Some(text) = &conversion.text {
        write_config(&new, text, readers).map_err(|err| {
            format!("left {old_shown} where it is: cannot write {new_shown}: {err}; run drawbar install again")
        })?;
    }
    say(format!("moved cargo-lane's config from {old_shown} into {new_shown}:"));
    for report in &conversion.reports {
        for line in describe(report, &new_shown.to_string()) {
            say(format!("  {line}"));
        }
    }
    fs::rename(&old, &moved).map_err(|err| {
        format!(
            "cannot rename {old_shown} to {}: {err}; {new_shown} holds its keys now, so run drawbar install again \
             or remove {old_shown}",
            moved.display()
        )
    })?;
    say(format!(
        "renamed {old_shown} to {}: the cargo lane reads [lane.cargo] and [pool] in {new_shown}, and nothing reads the \
         old file",
        moved.display()
    ));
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
