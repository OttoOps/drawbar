//! Routing controls for parallel agent sessions.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::json;

use super::{Policy, policy};
use crate::config::{self, Config, lane::Offload, pool::valid_slug};
use crate::{install, pool};

const USAGE: &str =
    "Usage: drawbar agents [status [--json] | enable | allow cargo|browser|both | local [status|on|off]]

  status   Check this checkout, shims, npm and limits
  enable   Require Boat for heavy agent jobs and register npm's script shell
  allow    Approve this GitHub repository for upload, including uncommitted
           and untracked files after exclusions. Run in an owner's terminal.
  local    Open or close local exceptions in an owner's terminal

A full pool waits or returns 75. A policy refusal returns 77. Interactive dev servers stay here.";
const NPM_SHELL: &str = include_str!("../../contrib/cargo-lane/npm-shell");
const LAUNCHER: &str = ".config/drawbar/npm-shell";

fn slug(url: &str) -> Option<String> {
    let repo = ["git@github.com:", "https://github.com/", "ssh://git@github.com/"]
        .iter()
        .find_map(|prefix| url.trim().strip_prefix(prefix))?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    valid_slug(repo).then(|| repo.to_owned())
}

fn origin() -> Option<String> {
    let result = Command::new("git").args(["remote", "get-url", "origin"]).output().ok()?;
    result.status.success().then(|| slug(&String::from_utf8_lossy(&result.stdout)))?
}

fn npm(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("npm")
        .current_dir(dir)
        .arg("config")
        .args(args)
        .env("npm_config_update_notifier", "false")
        .env("npm_config_logs_max", "0")
        .env("npm_config_offline", "true")
        .output()
        .map_err(|e| format!("cannot run npm ({e})"))?;
    if !out.status.success() {
        return Err(format!("npm config {} failed ({})", args[0], out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The files [`enable`] writes for `layout`: the policy marker and npm's script shell.
pub(crate) fn files(layout: &install::Layout) -> [PathBuf; 2] {
    [layout.opt.join("boat-only"), layout.home.join(LAUNCHER)]
}

/// The lines of `~/.npmrc`, npm's user config, that select its script shell. Reading them runs no
/// npm, which could write to its cache.
pub(crate) fn npm_selection(layout: &install::Layout) -> Result<Vec<String>, String> {
    let path = layout.home.join(".npmrc");
    let text = match fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {} ({e})", path.display())),
    };
    let selects = |line: &&str| line.trim_start_matches([' ', '\t', '"', '\'']).starts_with("script-shell");
    Ok(String::from_utf8_lossy(&text).lines().filter(selects).map(str::to_owned).collect())
}

fn shell(home: &Path) -> Result<String, String> {
    if env::vars_os().any(|(key, value)| {
        key.eq_ignore_ascii_case("npm_config_userconfig")
            && !value.is_empty()
            && Path::new(&value) != home.join(".npmrc")
    }) {
        return Err("unset npm_config_userconfig to use the installed home's .npmrc".into());
    }
    npm(home, &["get", "script-shell", "--location=user"])
}

fn script_matches(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.uid() == rustix::process::geteuid().as_raw() && m.mode() & 0o122 == 0o100)
        && fs::read_to_string(path).is_ok_and(|s| s == NPM_SHELL)
}

fn write_new(path: &Path, contents: &str, mode: u32) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("cannot create {} ({e})", path.display()))?;
    if let Err(e) = file.write_all(contents.as_bytes()).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(path);
        return Err(format!("cannot write {} ({e})", path.display()));
    }
    Ok(())
}

fn enable(home: &Path, cfg: &Config) -> Result<(), String> {
    let opt = home.join(install::INSTALL_DIR);
    let binary = opt.join("drawbar");
    if env::current_exe().ok().as_ref() != Some(&binary)
        || !cfg.lane.enabled
        || !cfg.pool.enabled
        || ["cargo", "browser-lane", "boat"]
            .iter()
            .any(|name| home.join(".local/bin").join(name).canonicalize().ok().as_ref() != Some(&binary))
    {
        return Err(
            "run drawbar install with the lane and pool enabled, then use ~/.local/bin/drawbar agents enable".into()
        );
    }
    let location = config::Location::from_env();
    if location.file != Some(home.join(".config/drawbar/config.toml"))
        || env::var_os("XDG_STATE_HOME").is_some_and(|p| !p.is_empty() && Path::new(&p) != home.join(".local/state"))
    {
        return Err("agent routing uses the installed home, ~/.config and ~/.local/state for one shared queue".into());
    }
    pool::open_store().and_then(|store| store.read()).map_err(|e| format!("cannot use the shared queue ({e})"))?;
    let launcher = home.join(LAUNCHER);
    crate::events::make_dir(&home.join(".config/drawbar")).map_err(|e| format!("cannot register npm-shell ({e})"))?;
    let configured = shell(home)?;
    if configured != "null" && Path::new(&configured) != launcher {
        return Err("npm already uses a custom script-shell. Kept it unchanged".into());
    }
    if !script_matches(&launcher) {
        write_new(&launcher, NPM_SHELL, 0o755)?;
    }
    if configured == "null" {
        let name = launcher.to_str().ok_or("npm's script-shell needs a UTF-8 path")?;
        npm(home, &["set", "script-shell", name, "--location=user"])?;
    }
    if Path::new(&shell(home)?) != launcher {
        return Err("npm did not select Drawbar's script shell".into());
    }
    let rule = opt.join("boat-only");
    if !rule.try_exists().map_err(|e| e.to_string())? {
        write_new(&rule, "", 0o600)?;
    }
    if Policy::current() == Policy::Standard {
        return Err("could not activate the installed agent policy".into());
    }
    Ok(())
}

pub(crate) fn check_install(layout: &install::Layout, remove: bool) -> Result<(), String> {
    let marker = layout.opt.join("boat-only");
    if fs::symlink_metadata(marker).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        || !policy::agent(Policy::Boat)
    {
        return Ok(());
    }
    if !remove {
        let cfg = config::load_file(
            layout.config.file.as_deref().ok_or("cannot locate the Drawbar config")?,
            Some(&layout.home),
        )
        .map_err(|err| format!("cannot check agent routing ({err})"))?;
        if cfg.lane.enabled && cfg.pool.enabled {
            return Ok(());
        }
    }
    Err("only the owner outside an agent can remove Boat routing or its shims".into())
}

pub(crate) fn uninstall(layout: &install::Layout) -> Result<(), String> {
    uninstall_with(layout, &policy::runtime())
}

fn uninstall_with(layout: &install::Layout, runtime: &Path) -> Result<(), String> {
    let rule = layout.opt.join("boat-only");
    let launcher = layout.home.join(LAUNCHER);
    if script_matches(&launcher) {
        match shell(&layout.home) {
            Ok(value) if Path::new(&value) == launcher => {
                npm(&layout.home, &["delete", "script-shell", "--location=user"])?;
                if Path::new(&shell(&layout.home)?) == launcher {
                    return Err("npm still uses the Drawbar shell. Kept it in place".into());
                }
                fs::remove_file(launcher).map_err(|e| e.to_string())?;
            }
            Ok(_) => fs::remove_file(launcher).map_err(|e| e.to_string())?,
            Err(_) => eprintln!("drawbar: kept the npm shell, which delegates to /bin/sh after uninstall"),
        }
    }
    if fs::symlink_metadata(&rule).is_ok_and(|m| m.is_file() && m.len() == 0) {
        let permit = policy::permit_path(&rule, runtime).map_err(|e| e.to_string())?;
        policy::revoke(&permit).map_err(|e| format!("cannot close local exceptions at {} ({e})", permit.display()))?;
        fs::remove_file(rule).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn approved(cfg: &Config, repo: &str) -> (bool, bool) {
    let cargo = cfg.lane.cargo.offload_repos.iter().any(|s| s.split(':').next() == Some(repo));
    (cargo, cfg.lane.browser.repos.iter().any(|s| s == repo))
}

fn append_repo(text: &mut String, section: &str, key: &str, repo: &str, empty: bool) {
    let header = format!("[lane.{section}]");
    let mut start = 0;
    let mut at = None;
    for line in text.split_inclusive('\n') {
        let name = line.split('#').next().unwrap_or("").trim();
        if name.starts_with('[') && at.is_some() {
            break;
        }
        if name == header {
            at = Some(start + line.len());
        } else if at.is_some() && name.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if let Some(index) = line.find('[') {
                let comma = if empty { "" } else { ", " };
                text.insert_str(start + index + 1, &format!("\"{repo}\"{comma}"));
                return;
            }
        }
        start += line.len();
    }
    let row = format!("{key} = [\"{repo}\"]\n");
    if let Some(at) = at {
        let prefix = if text[..at].ends_with('\n') { "" } else { "\n" };
        text.insert_str(at, &format!("{prefix}{row}"));
    } else {
        text.push_str(&format!("\n{header}\n{row}"));
    }
}

fn approve(path: &Path, home: &Path, repo: &str, kind: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("cannot locate the config directory")?;
    let _lock = super::lock_dir(dir, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|e| format!("cannot lock {} ({e})", dir.display()))?;
    let before = config::read_text(path).map_err(|e| e.to_string())?;
    let mut text = before.clone().unwrap_or_default();
    let mut expected = config::parse(&text, Some(home)).map_err(|e| e.to_string())?;
    let (cargo, browser) = approved(&expected, repo);
    if !cargo && kind != "browser" {
        let repos = &mut expected.lane.cargo.offload_repos;
        append_repo(&mut text, "cargo", "offload_repos", repo, repos.is_empty());
        repos.insert(0, repo.to_owned());
    }
    if !browser && kind != "cargo" {
        let repos = &mut expected.lane.browser.repos;
        append_repo(&mut text, "browser", "repos", repo, repos.is_empty());
        repos.insert(0, repo.to_owned());
    }
    if before.as_deref() == Some(&text) {
        return Ok(());
    }
    if text.len() as u64 > config::MAX_CONFIG_BYTES || config::parse(&text, Some(home)).ok() != Some(expected) {
        return Err(format!("cannot safely add {repo} to this TOML layout. Kept {} unchanged", path.display()));
    }
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(format!("refusing to replace {}", path.display()));
    }
    let tmp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    write_new(&tmp, &text, 0o600)?;
    let result = match config::read_text(path) {
        Ok(current) if current == before => fs::rename(&tmp, path).map_err(|e| e.to_string()),
        _ => Err("the config changed during approval. Try again".to_owned()),
    };
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn on_path(name: &str, binary: &Path) -> bool {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .map(|p| p.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .and_then(|p| p.canonicalize().ok())
        .as_deref()
        == Some(binary)
}

pub(crate) fn npm_active(home: &Path, project: &Path) -> bool {
    let launcher = home.join(LAUNCHER);
    script_matches(&launcher) && npm(project, &["get", "script-shell"]).is_ok_and(|v| Path::new(&v) == launcher)
}

fn status(home: &Path, cfg: &Config, as_json: bool) {
    let policy = Policy::current();
    let agent = policy::agent(policy);
    let repo = origin();
    let (cargo, browser) = repo.as_deref().map_or((false, false), |r| approved(cfg, r));
    let npm_ok = npm_active(home, Path::new("."));
    let binary = home.join(install::INSTALL_DIR).join("drawbar");
    let missing: Vec<&str> =
        ["cargo", "browser-lane", "boat"].into_iter().filter(|name| !on_path(name, &binary)).collect();
    let base = &cfg.pool.agent;
    let percent =
        pool::open_store().and_then(|s| s.read()).map_or(100, |d| d.grown(pool::time::now(), base.max_growth));
    let active = base.grown(percent);
    let browsers = |a: &config::pool::AgentClass| a.groups.get("browser").and_then(|g| g.max_held);
    let reserve = cfg.pool.min_plan_hours;
    let off = cfg.lane.cargo.offload == Offload::Off;
    if as_json {
        println!(
            "{}",
            json!({
                "policy":policy.name(), "agent":agent, "repository":repo, "cargo":cargo, "offloadDisabled":off,
                "browser":browser, "npm":npm_ok, "missingShims":missing, "minPlanHours":reserve,
                "growthPercent":percent, "maxRunning":active.max_running, "baseRunning":base.max_running,
                "maxBrowser":browsers(&active), "baseBrowser":browsers(base),
                "maxSize":active.max_running_size, "baseSize":base.max_running_size, "maxGrowth":base.max_growth,
            })
        );
        return;
    }
    println!(
        "{}",
        match policy {
            Policy::Standard => "Standard routing. Run `drawbar agents enable` for Boat-only agent jobs.",
            Policy::Boat => "Boat required for agents. Local exceptions are closed.",
            Policy::Permit =>
                "Boat by default. Local exceptions are open until closed or the runtime directory is cleared.",
        }
    );
    println!("Session    {}", if agent { "agent" } else { "operator" });
    println!("Repository {}", repo.as_deref().unwrap_or("no supported GitHub origin"));
    let permission = |yes| if yes { "approved" } else { "blocked" };
    println!("Uploads    Cargo {} · browser {}", permission(cargo), permission(browser));
    if off {
        println!(
            "Cargo      Offload disabled in the config. Agent runs require Boat when local exceptions are closed."
        );
    }
    if !missing.is_empty() {
        println!("PATH       Put ~/.local/bin first for {}", missing.join(", "));
    }
    println!(
        "npm        {}",
        if npm_ok { "Drawbar script shell active" } else { "not routed here. Check npm config get script-shell" }
    );
    println!(
        "Pool       Up to {} agent slots (base {}, {}% of base), {} VM-hours reserved",
        active.max_running, base.max_running, percent, reserve
    );
    if let Some(size) = active.max_running_size {
        println!("Size       Combined limit of {size} default-size machines");
    }
    if let (Some(max), Some(normal)) = (browsers(&active), browsers(base)) {
        let unit = if max == 1 { "lease" } else { "leases" };
        println!("Browser    Up to {max} {unit} (base {normal})");
    }
    if base.max_growth > 1 {
        println!("Growth     Up to {}x base when included hours and starts allow", base.max_growth);
    }
    if reserve == 0 {
        println!("Credits    No included-hours reserve. Check paid overages on Boat.");
    }
    println!("Local      Vite development servers and interactive previews");
    if repo.is_some() && !(cargo && browser) {
        let kind = if cargo {
            "browser"
        } else if browser {
            "cargo"
        } else {
            "both"
        };
        println!("Owner      To approve uploads, run `drawbar agents allow {kind}` outside an agent.");
    }
    println!(
        "A busy pool queues or returns 75. A refusal returns 77. Run `drawbar pool status` for live credits and leases."
    );
}

fn run_inner(action: &str, arg: Option<&str>) -> Result<(), String> {
    let location = super::location();
    let home = location.home.as_deref().ok_or("HOME must be an absolute path")?;
    let file = location.file.as_deref().ok_or("cannot locate the Drawbar config")?;
    let load = || config::load_file(file, Some(home)).map_err(|e| format!("fix {} ({e})", file.display()));
    let mut cfg = load()?;
    match action {
        "enable" => enable(home, &cfg)?,
        "allow" => {
            if Policy::current() == Policy::Standard {
                return Err("run drawbar agents enable first".into());
            }
            let name = origin().ok_or("run from a working copy with a GitHub origin")?;
            approve(file, home, &name, arg.unwrap_or_default())?;
            println!("Approved {name} working copies including uncommitted and untracked files after exclusions.");
            if arg != Some("cargo") {
                println!("Prepare the browser snapshot with `browser-lane golden {name}`.");
            }
            cfg = load()?;
        }
        _ => {}
    }
    status(home, &cfg, arg == Some("--json"));
    Ok(())
}

/// Runs `drawbar agents`.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let action = args.next().unwrap_or_else(|| "status".into());
    if action == "local" {
        let policy = Policy::current();
        return policy.local(args, policy::agent(policy));
    }
    let value = args.next();
    let action = action.to_str().unwrap_or_default();
    let arg = value.as_deref().and_then(|v| v.to_str());
    match (action, arg) {
        ("--help" | "-h" | "help", _) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ("allow", Some("browser" | "cargo" | "both")) if !policy::operator() => {
            eprintln!("Only the owner in an interactive terminal outside an agent can approve uploads.");
            return ExitCode::from(77);
        }
        ("status", None | Some("--json")) | ("enable", None) | ("allow", Some("browser" | "cargo" | "both"))
            if args.next().is_none() && value.is_some() == arg.is_some() => {}
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    match run_inner(action, arg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("drawbar agents: {why}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane::tests::TempDir;

    #[test]
    fn approvals_preserve_every_other_setting_and_comment() {
        let dir = TempDir::new();
        let path = dir.0.join("config.toml");
        let body =
            "# before\n[pool]\nmin_plan_hours=75\n[lane.cargo]\noffload_repos = [\n  \"test/other:1:2\", # keep\n]\n";
        fs::write(&path, body).unwrap();
        approve(&path, &dir.0, "test/app", "both").unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("# keep"));
        assert!(after.starts_with("# before"));
        let cfg = config::parse(&after, None).unwrap();
        assert_eq!(approved(&cfg, "test/app"), (true, true));
        assert_eq!(approved(&cfg, "test/other"), (true, false));
        assert_eq!(cfg.pool.min_plan_hours, 75);
        approve(&path, &dir.0, "test/app", "both").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), after);
    }

    #[test]
    fn concurrent_approvals_keep_every_repo_and_the_plan_reserve() {
        let dir = TempDir::new();
        let file = dir.0.join("config.toml");
        fs::write(&file, "[pool]\nmin_plan_hours=75\n").unwrap();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for i in 0..8 {
                let (start, file, home) = (&start, &file, &dir.0);
                scope.spawn(move || {
                    start.wait();
                    approve(file, home, &format!("test/app-{i}"), "both").unwrap();
                });
            }
        });
        let cfg = config::load_file(&file, Some(&dir.0)).unwrap();
        assert_eq!(cfg.pool.min_plan_hours, 75);
        for i in 0..8 {
            assert_eq!(approved(&cfg, &format!("test/app-{i}")), (true, true));
        }
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn uninstall_closes_local_exceptions_before_it_removes_the_policy() {
        let dir = TempDir::new();
        let home = dir.0.join("home");
        let layout = install::Layout::from_lookup(|name| (name == "HOME").then(|| home.clone().into())).unwrap();
        let legacy = dir.0.join("drawbar-local");
        let rule = layout.opt.join("boat-only");
        fs::create_dir_all(&layout.opt).unwrap();

        fs::write(&legacy, "").unwrap();
        uninstall_with(&layout, &dir.0).unwrap();
        assert!(legacy.exists());

        fs::write(&rule, "").unwrap();
        let permit = policy::permit_path(&rule, &dir.0).unwrap();
        fs::write(&permit, "").unwrap();
        uninstall_with(&layout, &dir.0).unwrap();
        assert!(!permit.exists() && !rule.exists());
        assert!(legacy.exists());

        fs::write(&rule, "").unwrap();
        fs::create_dir(policy::permit_path(&rule, &dir.0).unwrap()).unwrap();
        assert!(uninstall_with(&layout, &dir.0).is_err());
        assert!(rule.exists());
    }

    #[test]
    fn approval_works_for_a_new_project_and_keeps_unfamiliar_layouts_intact() {
        let dir = TempDir::new();
        let path = dir.0.join("config.toml");
        approve(&path, &dir.0, "test/app", "cargo").unwrap();
        let cfg = config::load_file(&path, None).unwrap();
        assert_eq!(approved(&cfg, "test/app"), (true, false));
        let body = "lane.browser.repos = [\"test/other\"]\n";
        fs::write(&path, body).unwrap();
        assert!(approve(&path, &dir.0, "test/app", "browser").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), body);
    }
}
