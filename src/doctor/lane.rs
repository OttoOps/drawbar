//! The cargo lane's checks (ADR 0041), which replace `cargo-lane doctor`: whether the lane is
//! installed, the lane directory the installed binary runs, the tools the lane runs, its links in
//! `~/.local/bin`, `cargo` on `PATH` and the real cargo behind it, its units and slice, the pool
//! reaper units of an earlier lane still in place, its config, its state, and its runs in the last
//! day.
//!
//! A lane that `lane.enabled = false` switched off, or that is not installed, passes with a line
//! saying how to add it. Only an installed lane gets the checks after `lane.install`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rustix::fs::{Access, access};
use serde_json::Value;

use super::{Check, Context, PATH_FIX, is_executable_file};
use crate::config::convert::moved_path;
use crate::config::lane::{CargoLane, Run, Scope, for_run};
use crate::install::{
    LANE_DROP_IN, LANE_RETIRED, LANE_UNITS, Layout, Slot, classify, lane_installed, legacy_install, loads_ours,
    took_over, unit_is_ours,
};
use crate::lane::{self as embedded, SCRIPTS};
use crate::pool::time;
use crate::resolve;

/// The programs the lane's scripts run, which `PATH` has to hold.
pub const TOOLS: [&str; 4] = ["bash", "jq", "flock", "systemd-run"];
/// The environment variable naming the lane's state directory in place of the default.
pub const STATE_ENV: &str = "CARGO_LANE_STATE";
/// The environment variable naming the real cargo the lane runs.
pub const REAL_ENV: &str = "CARGO_LANE_REAL";
/// The environment variable that sets the lane's `scope` in place of its settings.
pub const SYSTEMD_ENV: &str = "CARGO_LANE_SYSTEMD";
const PROPERTIES: &str = "Id,LoadState,FragmentPath,NeedDaemonReload,ActiveState,MemoryCurrent,MemoryMax";
const DAY: u64 = 24 * 60 * 60;
const TAIL_BYTES: u64 = 8 << 20;

/// The lane's checks.
#[must_use]
pub fn checks(ctx: &Context<'_>) -> Vec<Check> {
    let Some(layout) = ctx.layout() else {
        return vec![Check::skip("lane.install", "HOME is not an absolute path, so ~/.local/bin is unknown")];
    };
    let legacy = legacy_install(&layout);
    let (first, installed) = install(ctx, &layout, legacy.as_deref());
    let mut out = vec![first];
    if !fs::symlink_metadata(layout.opt.join("boat-only")).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        out.push(agent_routing(ctx, &layout, installed));
    }
    if !installed {
        return out;
    }
    out.push(dir(&layout));
    out.push(tools(ctx, &layout));
    let (links, cargo_ours) = links(&layout, legacy.is_some());
    out.push(links);
    out.push(if cargo_ours {
        on_path(ctx, &layout)
    } else {
        Check::skip("lane.path", "~/.local/bin/cargo is not drawbar's link, which lane.links names")
    });
    out.push(real_cargo(ctx, &layout));
    let mut warnings = Vec::new();
    let run = for_run(
        &layout.config,
        |name| (ctx.var)(name),
        |line| warnings.push(line.strip_prefix("drawbar: ").unwrap_or(line).to_owned()),
    );
    let scope = &run.cargo.scope_slice;
    let mut names: Vec<&str> = LANE_UNITS.iter().map(|(name, _)| *name).collect();
    if !names.contains(&scope.as_str()) {
        names.push(scope);
    }
    let runtime = runtime_dir(ctx);
    let shown = show(&layout, &runtime, &names);
    out.push(units(&layout, shown.as_ref()));
    out.push(slice(ctx, &run.cargo, &runtime, shown.as_ref()));
    out.extend(retired(&layout));
    out.push(config(&run, &warnings));
    out.extend(old_config(&layout));
    let state = state_dir(ctx);
    out.push(state_check(state.as_deref()));
    out.push(runs(state.as_deref()));
    out
}

fn agent_routing(ctx: &Context<'_>, layout: &Layout, installed: bool) -> Check {
    const ID: &str = "lane.agents";
    if !installed || !ctx.settings().lane.enabled || !ctx.settings().pool.enabled {
        return Check::fail(
            ID,
            "Boat-only routing requires the lane and pool",
            "enable both and run `drawbar install`",
        );
    }
    if !embedded::agents::npm_active(&layout.home, ctx.cwd.unwrap_or(&layout.home)) {
        return Check::fail(
            ID,
            "npm is not using Drawbar's script shell in this directory",
            "check `npm config get script-shell` and project .npmrc, then run `drawbar agents enable`",
        );
    }
    Check::ok(ID, "Boat routing enabled and npm uses Drawbar in this directory")
}

fn config_file(layout: &Layout) -> String {
    layout
        .config
        .file
        .as_deref()
        .map_or_else(|| "~/.config/drawbar/config.toml".to_owned(), |f| f.display().to_string())
}

fn install(ctx: &Context<'_>, layout: &Layout, legacy: Option<&Path>) -> (Check, bool) {
    const ID: &str = "lane.install";
    let installed = lane_installed(layout);
    if !ctx.settings().lane.enabled {
        let check = if installed {
            Check::warn(
                ID,
                format!(
                    "enabled = false under [lane] in {}, but the cargo lane is still installed",
                    config_file(layout)
                ),
                "run `drawbar install`, which removes it",
            )
        } else if let Some(dir) = legacy {
            Check::warn(
                ID,
                format!(
                    "enabled = false under [lane] in {}, so drawbar's cargo lane is off, but the lane \
                     contrib/cargo-lane/install.sh installed in {} is in place, and no drawbar update carries it",
                    config_file(layout),
                    dir.display()
                ),
                "to have drawbar carry the lane, remove that line and run `drawbar install`, which takes it over",
            )
        } else {
            Check::ok(
                ID,
                format!(
                    "enabled = false under [lane] in {}, so the cargo lane is off; to add it, remove that line and run \
                     `drawbar install`",
                    config_file(layout)
                ),
            )
        };
        return (check, false);
    }
    if let Some(dir) = legacy {
        let check = Check::warn(
            ID,
            format!(
                "the lane contrib/cargo-lane/install.sh installed in {} is still in place, and no drawbar update \
                 carries it",
                dir.display()
            ),
            "run `drawbar install`, which takes it over (drawbar uninstall puts it back)",
        );
        return (check, installed);
    }
    if !installed {
        return (Check::ok(ID, "the cargo lane is not installed; run `drawbar install` to add it"), false);
    }
    let note = if took_over(layout) {
        "; it took over a lane contrib/cargo-lane/install.sh installed, which drawbar uninstall puts back"
    } else {
        ""
    };
    (Check::ok(ID, format!("the cargo lane is installed{note}")), true)
}

/// The binary's lane directory against the files it carries. Only the installed copy, or a copy of
/// it, knows which directory the lane's links run.
fn dir(layout: &Layout) -> Check {
    const ID: &str = "lane.dir";
    let version = crate::version();
    if !runs_installed_copy(layout) {
        return Check::skip(
            ID,
            format!(
                "this drawbar is not the installed copy {}, so it cannot tell which lane directory that copy runs; run \
                 `{}` doctor",
                layout.binary.display(),
                layout.bin.join("drawbar").display()
            ),
        );
    }
    let dir = layout.lane.join(embedded::dir_name());
    let shown = dir.display();
    match embedded::differences(&dir) {
        Ok(found) if found.is_empty() => {
            Check::ok(ID, format!("the cargo lane runs from {shown}, which holds the files drawbar {version} carries"))
        }
        Ok(found) => Check::fail(
            ID,
            format!("{shown} differs from the files drawbar {version} carries: {}", found.join("; ")),
            format!("move {shown} out of the way, then run `drawbar install`, which writes it again"),
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Check::fail(
            ID,
            format!("{shown}, the cargo lane drawbar {version} runs, is missing"),
            "run `drawbar install`, which writes it",
        ),
        Err(err) => Check::fail(ID, format!("cannot read {shown}: {err}"), format!("make {shown} readable")),
    }
}

/// Whether this process runs the installed copy, or a file with the same bytes.
fn runs_installed_copy(layout: &Layout) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let same = |a: &Path, b: &Path| fs::canonicalize(a).is_ok_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b));
    same(&exe, &layout.binary) || same_bytes(&exe, &layout.binary).unwrap_or(false)
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = a.read(&mut left)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

fn tools(ctx: &Context<'_>, layout: &Layout) -> Check {
    const ID: &str = "lane.tools";
    let dirs = ctx.path_dirs();
    let missing: Vec<&str> =
        TOOLS.into_iter().filter(|tool| !dirs.iter().any(|dir| is_executable_file(&dir.join(tool)))).collect();
    if missing.is_empty() {
        return Check::ok(ID, format!("PATH holds {}, which the cargo lane runs", list(&TOOLS)));
    }
    Check::fail(
        ID,
        format!("PATH holds no {}, which the cargo lane runs, so cargo calls fail", list(&missing)),
        format!(
            "install {}; or, to leave the lane off, set enabled = false under [lane] in {} and run `drawbar install`",
            list(&missing),
            config_file(layout)
        ),
    )
}

fn list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The lane's links in `~/.local/bin`, and whether `cargo` is drawbar's.
fn links(layout: &Layout, legacy: bool) -> (Check, bool) {
    const ID: &str = "lane.links";
    let mut problems = Vec::new();
    let (mut foreign, mut directory, mut cargo) = (false, None, false);
    for name in SCRIPTS {
        let link = layout.bin.join(name);
        let shown = link.display();
        match classify(layout, name) {
            Ok(Slot::Ours) => cargo |= name == "cargo",
            Ok(Slot::Missing) => problems.push(format!("{shown} is missing")),
            Ok(Slot::Directory) => {
                problems.push(format!("{shown} is a directory"));
                directory.get_or_insert(link);
            }
            Ok(Slot::Foreign | Slot::Legacy) => {
                problems.push(format!("{shown} is not drawbar's"));
                foreign = true;
            }
            Err(err) => problems.push(format!("cannot read {shown}: {err}")),
        }
    }
    if problems.is_empty() {
        let names = list(&SCRIPTS);
        let message = format!("{names} in {} link to {}", layout.bin.display(), layout.binary.display());
        return (Check::ok(ID, message), cargo);
    }
    let fix = match directory {
        Some(dir) => format!("move {} out of the way, then run `drawbar install`", dir.display()),
        None if foreign && !legacy => {
            "run `drawbar install --force`, which replaces them (drawbar uninstall puts them back)".to_owned()
        }
        None => "run `drawbar install`".to_owned(),
    };
    (Check::fail(ID, format!("{}, so cargo calls skip the lane", problems.join("; ")), fix), cargo)
}

fn on_path(ctx: &Context<'_>, layout: &Layout) -> Check {
    const ID: &str = "lane.path";
    let first = ctx.path_dirs().into_iter().map(|dir| dir.join("cargo")).find(|cargo| is_executable_file(cargo));
    let Some(cargo) = first else { return Check::fail(ID, "no cargo on PATH", PATH_FIX) };
    let installed = fs::canonicalize(&layout.binary).ok();
    if installed.is_some() && fs::canonicalize(&cargo).ok() == installed {
        return Check::ok(ID, format!("cargo on PATH is {}, the cargo lane", cargo.display()));
    }
    let message = if resolve::is_drawbar_binary(&cargo) {
        format!(
            "cargo on PATH is {}, a drawbar other than {}, so cargo runs that drawbar's lane",
            cargo.display(),
            layout.binary.display()
        )
    } else {
        format!("cargo on PATH is {}, not the cargo lane, so cargo runs outside its slice", cargo.display())
    };
    let fix = format!("put {} ahead of {} on PATH", layout.bin.display(), cargo.parent().unwrap_or(&cargo).display());
    Check::fail(ID, message, fix)
}

/// The real cargo the lane runs: `CARGO_LANE_REAL` when it names one, else the first `cargo` on
/// `PATH` that is neither a drawbar binary nor `contrib/cargo-lane`'s old shim script.
fn real_cargo(ctx: &Context<'_>, layout: &Layout) -> Check {
    const ID: &str = "lane.real-cargo";
    let real = |path: &Path| is_executable_file(path) && !resolve::is_drawbar_binary(path) && !old_shim(path);
    if let Some(named) = (ctx.var)(REAL_ENV).map(PathBuf::from).filter(|path| real(path)) {
        return Check::ok(
            ID,
            format!("the cargo lane runs the real cargo {}, which {REAL_ENV} names", named.display()),
        );
    }
    match ctx.path_dirs().into_iter().map(|dir| dir.join("cargo")).find(|cargo| real(cargo)) {
        Some(cargo) => Check::ok(ID, format!("the cargo lane runs the real cargo {}", cargo.display())),
        None => Check::warn(
            ID,
            "PATH holds no real cargo after the cargo lane's, so every cargo call fails",
            format!(
                "install Rust's cargo and put its directory on PATH, or set {REAL_ENV} to it; or, without Rust here, set \
                 enabled = false under [lane] in {} and run `drawbar install`, which removes the lane",
                config_file(layout)
            ),
        ),
    }
}

fn old_shim(path: &Path) -> bool {
    let mut head = Vec::new();
    File::open(path).and_then(|file| file.take(4096).read_to_end(&mut head)).is_ok()
        && head.starts_with(b"#!")
        && head.split(|&b| b == b'\n').any(|line| line == b"cargo_lane_shim=1")
}

/// One unit, as `systemctl --user show` reports it.
struct Shown {
    id: String,
    load_state: String,
    fragment: Option<PathBuf>,
    need_reload: bool,
    active_state: String,
    memory_current: Option<u64>,
    memory_max: Option<u64>,
}

/// `XDG_RUNTIME_DIR`, else `/run/user/<uid>`, which the lane sets before it asks systemd anything.
fn runtime_dir(ctx: &Context<'_>) -> PathBuf {
    (ctx.var)("XDG_RUNTIME_DIR")
        .map_or_else(|| PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw())), PathBuf::from)
}

fn show(layout: &Layout, runtime: &Path, names: &[&str]) -> Result<Vec<Shown>, String> {
    let output = Command::new(&layout.systemctl)
        .args(["--user", "show", "-p", PROPERTIES, "--"])
        .args(names)
        .env("XDG_RUNTIME_DIR", runtime)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("cannot run systemctl: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no error output");
        return Err(format!("`systemctl --user show` failed ({}): {first}", output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .split("\n\n")
        .filter_map(|block| {
            let field = |key: &str| block.lines().find_map(|line| line.strip_prefix(key)).filter(|v| !v.is_empty());
            let bytes = |key: &str| field(key).and_then(|v| v.parse::<u64>().ok());
            Some(Shown {
                id: field("Id=")?.to_owned(),
                load_state: field("LoadState=").unwrap_or_default().to_owned(),
                fragment: field("FragmentPath=").map(PathBuf::from),
                need_reload: field("NeedDaemonReload=") == Some("yes"),
                active_state: field("ActiveState=").unwrap_or_default().to_owned(),
                memory_current: bytes("MemoryCurrent="),
                memory_max: bytes("MemoryMax="),
            })
        })
        .collect())
}

/// The lane's unit files are drawbar's, and systemd loads each from where drawbar wrote it.
fn units(layout: &Layout, shown: Result<&Vec<Shown>, &String>) -> Check {
    const ID: &str = "lane.units";
    let names = LANE_UNITS.iter().map(|(name, _)| *name).chain([LANE_DROP_IN]);
    let (mut fails, mut warns) = (Vec::new(), Vec::new());
    let (mut missing, mut foreign, mut elsewhere, mut masked) = (false, None, None, None);
    for name in names.clone() {
        let path = layout.units.join(name);
        match unit_is_ours(&path) {
            Ok(Some(true)) => {}
            Ok(None) => {
                fails.push(format!("{} is missing", path.display()));
                missing = true;
            }
            Ok(Some(false)) => {
                fails.push(format!("{} is not drawbar's", path.display()));
                foreign.get_or_insert(path);
            }
            Err(err) => fails.push(format!("cannot read {}: {err}", path.display())),
        }
    }
    let shown = match shown {
        Ok(shown) => Some(shown),
        Err(why) if fails.is_empty() => {
            return Check::skip(ID, format!("cannot ask systemd whether it loads the cargo lane's units: {why}"));
        }
        Err(_) => None,
    };
    for (name, _) in LANE_UNITS {
        let Some(shown) = shown else { break };
        let Some(unit) = shown.iter().find(|unit| unit.id == name) else {
            fails.push(format!("`systemctl --user show` reports nothing for {name}"));
            continue;
        };
        let fragment = unit.fragment.as_deref();
        match unit.load_state.as_str() {
            "loaded" | "" if !loads_ours(layout, name, fragment) => {
                let file = fragment.unwrap_or(Path::new("")).display().to_string();
                fails.push(format!(
                    "systemd loads {name} from {file}, not drawbar's {}",
                    layout.units.join(name).display()
                ));
                elsewhere.get_or_insert(file);
            }
            "loaded" | "" if unit.need_reload => warns.push(format!("{name} changed since systemd last loaded it")),
            "loaded" | "" => {}
            "not-found" => warns.push(format!("systemd has not loaded {name}")),
            "masked" => {
                fails.push(format!("{name} is masked"));
                masked.get_or_insert(name);
            }
            state => {
                fails.push(format!("systemd cannot load {name} ({state}); `systemctl --user status {name}` says why"))
            }
        }
    }
    let reload = "run `systemctl --user daemon-reload`";
    if !fails.is_empty() {
        let fix = if let Some(path) = foreign {
            format!("move {} out of the way, then run `drawbar install`", path.display())
        } else if missing {
            "run `drawbar install`".to_owned()
        } else if let Some(file) = elsewhere {
            format!("move {file} out of the way, then {reload}")
        } else if let Some(name) = masked {
            format!("run `systemctl --user unmask {name}`")
        } else {
            reload.to_owned()
        };
        fails.extend(warns);
        return Check::fail(ID, fails.join("; "), fix);
    }
    if !warns.is_empty() {
        return Check::warn(ID, warns.join("; "), reload);
    }
    let count = names.count();
    Check::ok(
        ID,
        format!(
            "the cargo lane's {count} unit files are drawbar's, and systemd loads them from {}",
            layout.units.display()
        ),
    )
}

/// The slice the lane's runs go in, as `cargo-lane status` reports it.
fn slice(ctx: &Context<'_>, cargo: &CargoLane, runtime: &Path, shown: Result<&Vec<Shown>, &String>) -> Check {
    const ID: &str = "lane.slice";
    let name = cargo.scope_slice.as_str();
    let set = (ctx.var)(SYSTEMD_ENV).map(|value| value.to_string_lossy().into_owned());
    let mode = match (set.as_deref(), cargo.scope) {
        (Some("off" | "0"), _) | (None, Scope::Off) => Scope::Off,
        (Some("on" | "1"), _) | (None, Scope::On) => Scope::On,
        _ => Scope::Auto,
    };
    let source = set.as_ref().map_or_else(
        || format!("scope = \"{}\" under [lane.cargo]", if mode == Scope::Off { "off" } else { "on" }),
        |value| format!("{SYSTEMD_ENV}={value}"),
    );
    if mode == Scope::Off {
        return Check::ok(ID, format!("{source}, so cargo runs outside {name}"));
    }
    let run = ctx.path_dirs().into_iter().map(|dir| dir.join("systemd-run")).find(|path| is_executable_file(path));
    let (consequence, fix) = if mode == Scope::On && run.is_some() {
        let loosen = if set.is_some() { format!("unset {SYSTEMD_ENV}") } else { "set scope = \"auto\"".to_owned() };
        (
            format!("so every cargo build, check, test and lint fails, since {source} forces a scope"),
            format!("check `systemctl --user status`; or, to let cargo run unscoped meanwhile, {loosen}"),
        )
    } else {
        (
            format!("so cargo runs unscoped, outside {name}'s cap"),
            "check `systemctl --user status`; cargo runs in the slice again once a scope starts".to_owned(),
        )
    };
    let shown = match shown {
        Ok(shown) => shown,
        Err(why) => {
            return Check::warn(ID, format!("the systemd user manager does not answer ({why}), {consequence}"), fix);
        }
    };
    if let Err(why) = scope_starts(runtime, run.as_deref()) {
        return Check::warn(ID, format!("{why}, {consequence}"), fix);
    }
    let Some(unit) = shown.iter().find(|unit| unit.id == name && !unit.active_state.is_empty()) else {
        return Check::ok(ID, format!("cargo runs in {name}"));
    };
    let gib = |bytes: u64| format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30));
    let mut message = format!("cargo runs in {name}, which is {}", unit.active_state);
    if let Some(current) = unit.memory_current {
        message.push_str(&format!(", using {}", gib(current)));
    }
    if let Some(max) = unit.memory_max {
        message.push_str(&format!(" of its {} MemoryMax", gib(max)));
    }
    Check::ok(ID, message)
}

/// Whether the lane can start a scope, as `cl_scope_ok` in `contrib/cargo-lane/lib/common.sh` asks.
fn scope_starts(runtime: &Path, run: Option<&Path>) -> Result<(), String> {
    let Some(run) = run else { return Err("PATH holds no systemd-run".to_owned()) };
    let bus = runtime.join("bus");
    if !fs::metadata(&bus).is_ok_and(|meta| meta.file_type().is_socket()) {
        return Err(format!("{} is not a socket", bus.display()));
    }
    let started = Command::new(run)
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .env("XDG_RUNTIME_DIR", runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if started { Ok(()) } else { Err(format!("`{} --user --scope` starts no scope", run.display())) }
}

/// The units of an earlier lane that install takes away, when any is still in place: the
/// cargo-lane pool's reaper, which `drawbar-pool-reap.timer` replaced (ADR 0045).
fn retired(layout: &Layout) -> Option<Check> {
    const ID: &str = "lane.retired";
    let left: Vec<(&str, bool)> = LANE_RETIRED
        .iter()
        .filter_map(|name| unit_is_ours(&layout.units.join(name)).ok().flatten().map(|ours| (*name, ours)))
        .collect();
    if left.is_empty() {
        return None;
    }
    let names: Vec<&str> = left.iter().map(|(name, _)| *name).collect();
    let fix = if left.iter().all(|(_, ours)| *ours) {
        "run `drawbar install`, which stops and removes them".to_owned()
    } else {
        format!(
            "drawbar did not write them: run `systemctl --user disable --now {}`, then remove them from {}",
            names.join(" "),
            layout.units.display()
        )
    };
    Some(Check::warn(
        ID,
        format!(
            "{} from an earlier cargo lane {} still installed; drawbar-pool-reap.timer reaps the lane's sandboxes now",
            names.join(" and "),
            if names.len() == 1 { "is" } else { "are" }
        ),
        fix,
    ))
}

/// The settings a cargo run gets: drawbar's config file, with any override over it.
fn config(run: &Run, warnings: &[String]) -> Check {
    const ID: &str = "lane.config";
    if !warnings.is_empty() {
        return Check::warn(
            ID,
            format!("each cargo call prints: {}", warnings.join("; ")),
            "fix or remove the file the message names",
        );
    }
    if !run.refused.is_empty() {
        return Check::warn(
            ID,
            format!("each cargo call prints: {}", run.refused.join("; ")),
            "remove those keys from the override, which an agent session can only tighten",
        );
    }
    Check::ok(ID, format!("the cargo lane reads its settings from {}", run.source))
}

/// cargo-lane's old config, which nothing reads once drawbar runs the lane.
fn old_config(layout: &Layout) -> Option<Check> {
    const ID: &str = "lane.old-config";
    let old = layout.config.old_lane_file()?;
    old.symlink_metadata().ok()?;
    let moved = moved_path(&old);
    let new = config_file(layout);
    Some(if moved.symlink_metadata().is_ok() {
        Check::warn(
            ID,
            format!(
                "drawbar moved cargo-lane's config into {new} before, as {} shows, and nothing reads {}",
                moved.display(),
                old.display()
            ),
            format!("move any key you still want into {new} by hand, then remove {}", old.display()),
        )
    } else {
        Check::warn(
            ID,
            format!("nothing reads {}, and its keys are not in {new} yet", old.display()),
            format!("run `drawbar install`, which moves its keys into {new}"),
        )
    })
}

/// The lane's state directory, as `contrib/cargo-lane/lib/common.sh` finds it.
fn state_dir(ctx: &Context<'_>) -> Option<PathBuf> {
    if let Some(dir) = (ctx.var)(STATE_ENV) {
        return Some(dir.into());
    }
    let base = (ctx.var)("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from((ctx.var)("HOME")?).join(".local/state")))?;
    Some(base.join("cargo-lane"))
}

fn state_check(dir: Option<&Path>) -> Check {
    const ID: &str = "lane.state";
    let Some(dir) = dir else {
        return Check::skip(ID, "neither CARGO_LANE_STATE, XDG_STATE_HOME nor HOME is set");
    };
    let shown = dir.display();
    match fs::metadata(dir) {
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            match dir.ancestors().skip(1).find(|parent| parent.symlink_metadata().is_ok()) {
                Some(parent)
                    if !fs::metadata(parent).is_ok_and(|meta| meta.is_dir())
                        || access(parent, Access::WRITE_OK | Access::EXEC_OK).is_err() =>
                {
                    Check::fail(
                        ID,
                        format!(
                            "{shown} is missing, and the cargo lane cannot make it in {}, so it records no runs",
                            parent.display()
                        ),
                        format!("make {} a directory writable by you, or set {STATE_ENV} to one", parent.display()),
                    )
                }
                _ => Check::ok(ID, format!("{shown} holds nothing yet; the first cargo run makes it")),
            }
        }
        Err(err) => Check::fail(ID, format!("cannot read {shown}: {err}"), format!("make {shown} readable")),
        Ok(meta) if !meta.is_dir() => Check::fail(
            ID,
            format!("{shown} is not a directory, so the cargo lane records no runs"),
            format!("move {shown} out of the way"),
        ),
        Ok(_) if access(dir, Access::WRITE_OK | Access::EXEC_OK).is_err() => Check::fail(
            ID,
            format!("{shown} is not writable, so the cargo lane records no runs"),
            format!("make {shown} writable by you"),
        ),
        Ok(_) => Check::ok(ID, format!("the cargo lane records its runs in {shown}")),
    }
}

/// The runs and bypasses of the last day, from the lane's `runs.jsonl` and `decisions.jsonl`.
fn runs(dir: Option<&Path>) -> Check {
    const ID: &str = "lane.runs";
    let since = time::now().saturating_sub(DAY);
    let recent = |file: &str| -> Vec<Value> {
        let Some(path) = dir.map(|dir| dir.join(file)) else { return Vec::new() };
        tail(&path)
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["t"].as_str().and_then(time::parse_rfc3339).is_some_and(|t| t >= since))
            .collect()
    };
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    let runs = recent("runs.jsonl");
    for run in &runs {
        *outcomes.entry(run["outcome"].as_str().unwrap_or("unknown").to_owned()).or_default() += 1;
    }
    let bypasses: Vec<Value> = recent("decisions.jsonl").into_iter().filter(|d| d["decision"] == "bypass").collect();
    let outside = bypasses.iter().filter(|d| d["in_slice"] != Value::Bool(true)).count();
    let mut message = if runs.is_empty() {
        "no cargo runs in the last day".to_owned()
    } else {
        let counts: Vec<String> = outcomes.iter().map(|(outcome, n)| format!("{n} {outcome}")).collect();
        format!("{} cargo runs in the last day: {}", runs.len(), counts.join(", "))
    };
    if !bypasses.is_empty() {
        message.push_str(&format!("; {} bypasses, {outside} of them outside the lane's slice", bypasses.len()));
    }
    Check::ok(ID, message)
}

/// The last [`TAIL_BYTES`] of `path`, from the first whole line, or nothing when it cannot be read.
fn tail(path: &Path) -> String {
    let read = || -> io::Result<String> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let start = len.saturating_sub(TAIL_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        Ok(if start > 0 { text.split_once('\n').map(|(_, rest)| rest.to_owned()).unwrap_or_default() } else { text })
    };
    read().unwrap_or_default()
}
