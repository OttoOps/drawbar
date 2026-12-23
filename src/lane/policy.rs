use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, IsTerminal, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::config::lane::AGENT_ENV;

use super::Policy;

fn rule_path() -> io::Result<PathBuf> {
    let exe = env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| io::Error::other("cannot locate the installed executable"))?;
    Ok(dir.join("boat-only"))
}

pub(super) fn runtime() -> PathBuf {
    let uid = rustix::process::getuid().as_raw();
    format!("/run/user/{uid}").into()
}

pub(super) fn permit_path(rule: &Path, runtime: &Path) -> io::Result<PathBuf> {
    let m = fs::symlink_metadata(rule)?;
    Ok(runtime.join(format!("drawbar-local-{}-{}-{}-{}", m.dev(), m.ino(), m.ctime(), m.ctime_nsec())))
}

fn installed(rule: &Path, runtime: &Path, owner: u32) -> Policy {
    match permit_path(rule, runtime) {
        Ok(permit) => read(rule, &permit, owner),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Policy::Standard,
        Err(_) => Policy::Boat,
    }
}

fn marker(path: &Path, owner: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.uid() == owner && m.mode() & 0o022 == 0 && m.len() == 0)
}

fn permit_directory(permit: &Path, owner: u32) -> bool {
    permit
        .parent()
        .and_then(|p| fs::symlink_metadata(p).ok())
        .is_some_and(|m| m.is_dir() && m.uid() == owner && m.mode() & 0o022 == 0)
}

pub(super) fn revoke(permit: &Path) -> io::Result<()> {
    match fs::remove_file(permit) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn read(rule: &Path, permit: &Path, owner: u32) -> Policy {
    match fs::symlink_metadata(rule) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Policy::Standard,
        _ => {}
    }
    if marker(rule, owner) && permit_directory(permit, owner) && marker(permit, owner) {
        Policy::Permit
    } else {
        Policy::Boat
    }
}

fn change_local(rule: &Path, permit: &Path, owner: u32, on: bool) -> io::Result<()> {
    if !marker(rule, owner) || !permit_directory(permit, owner) {
        return Err(io::Error::other("the policy or runtime directory is missing or malformed"));
    }
    if on {
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(permit) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && marker(permit, owner) => {}
            Err(e) => return Err(e),
        }
    } else {
        revoke(permit)?;
    }
    let expected = if on { Policy::Permit } else { Policy::Boat };
    if read(rule, permit, owner) != expected {
        return Err(io::Error::other("local access did not reach the requested state"));
    }
    Ok(())
}

impl Policy {
    pub(super) fn current() -> Self {
        rule_path().map(|rule| installed(&rule, &runtime(), rustix::process::getuid().as_raw())).unwrap_or(Self::Boat)
    }

    pub(super) fn local(self, args: impl Iterator<Item = OsString>, agent: bool) -> ExitCode {
        let mut args = args;
        let action = args.next().unwrap_or_else(|| "status".into());
        if args.next().is_some() || !["on", "off", "status"].iter().any(|a| action == *a) {
            eprintln!("usage: drawbar agents local [status|on|off]");
            return ExitCode::from(2);
        }
        if action != "status" {
            if agent || !operator() {
                eprintln!(
                    "drawbar agents local: only the owner in an interactive terminal outside an agent can change local access"
                );
                return ExitCode::from(77);
            }
            if self == Self::Standard {
                eprintln!("drawbar agents local: run `drawbar agents enable` first");
                return ExitCode::from(77);
            }
            let result = rule_path().and_then(|rule| {
                let permit = permit_path(&rule, &runtime())?;
                change_local(&rule, &permit, rustix::process::getuid().as_raw(), action == "on")
            });
            if let Err(e) = result {
                eprintln!("drawbar agents local: could not change local access: {e}");
                return ExitCode::FAILURE;
            }
        }
        println!(
            "{}",
            match Self::current() {
                Self::Standard => "standard routing (agent offload not enabled)",
                Self::Boat => "local agent runs off (Boat required)",
                Self::Permit => "local agent runs allowed until switched off or the runtime directory is cleared",
            }
        );
        ExitCode::SUCCESS
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Process {
    command: String,
    parent: u32,
    group: i32,
    tty: i32,
    foreground: i32,
    start: u64,
}

impl Process {
    fn read(proc: &Path, pid: u32) -> Option<Self> {
        let stat = fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
        let (prefix, fields) = stat.rsplit_once(')')?;
        let (number, command) = prefix.split_once(" (")?;
        if number.parse::<u32>().ok()? != pid {
            return None;
        }
        let fields: Vec<_> = fields.split_whitespace().collect();
        if !matches!(*fields.first()?, "R" | "S" | "D" | "T" | "t" | "I") {
            return None;
        }
        Some(Self {
            command: command.to_owned(),
            parent: fields.get(1)?.parse().ok()?,
            group: fields.get(2)?.parse().ok()?,
            tty: fields.get(4)?.parse().ok()?,
            foreground: fields.get(5)?.parse().ok()?,
            start: fields.get(19)?.parse().ok()?,
        })
    }

    fn in_foreground(&self) -> bool {
        self.tty != 0 && self.group > 0 && self.group == self.foreground
    }
}

fn harness(path: &str) -> bool {
    let path = Path::new(path);
    matches!(
        path.file_name().and_then(|s| s.to_str()),
        Some(
            "claude"
                | "codex"
                | "gemini"
                | "agy"
                | "antigravity"
                | "opencode"
                | "aider"
                | "goose"
                | "amp"
                | "cursor-agent"
                | "qwen"
                | "droid"
        )
    ) || [
        "@anthropic-ai/claude-code/cli.js",
        "@openai/codex/bin/codex.js",
        "@google/gemini-cli/dist/index.js",
        "opencode-ai/bin/opencode",
    ]
    .iter()
    .any(|suffix| path.ends_with(suffix))
}

fn command_is_agent(path: &Path) -> Option<bool> {
    let mut input = BufReader::new(fs::File::open(path).ok()?.take(16384));
    let mut next = || {
        let mut arg = Vec::new();
        input.read_until(0, &mut arg).ok()?;
        (arg.pop()? == 0).then_some(())?;
        String::from_utf8(arg).ok()
    };
    let program = next()?;
    if program.is_empty() {
        return None;
    }
    if harness(&program) {
        return Some(true);
    }
    let interpreter = Path::new(&program).file_name()?.to_str()?;
    let node = matches!(interpreter, "node" | "nodejs");
    if !node && !matches!(interpreter, "bun" | "python" | "python3") {
        return Some(false);
    }
    for _ in 0..16 {
        let arg = next()?;
        match arg.as_str() {
            "-e" | "--eval" | "-p" | "--print" | "-c" | "-" => return Some(false),
            "--" => return Some(harness(&next()?)),
            "-r"
            | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "-C"
            | "--conditions"
            | "--env-file"
            | "--env-file-if-exists"
            | "--title"
            | "--input-type"
            | "--inspect-port"
            | "--icu-data-dir"
            | "--openssl-config"
            | "--redirect-warnings"
            | "--diagnostic-dir" => {
                next()?;
            }
            "-m" => return Some(next()? == "aider"),
            "--no-warnings"
            | "--enable-source-maps"
            | "--experimental-modules"
            | "--trace-warnings"
            | "--inspect"
            | "--inspect-brk"
            | "--no-deprecation"
            | "--preserve-symlinks" => {}
            _ if arg.starts_with('-') && node && !arg.contains('=') => return None,
            _ if arg.starts_with('-') => {}
            _ => return Some(harness(&arg)),
        }
    }
    None
}

fn cgroup_is_agent(text: &str) -> Option<bool> {
    let mut seen = false;
    let mut agent = false;
    for line in text.lines() {
        let mut parts = line.splitn(3, ':');
        parts.next()?.parse::<u32>().ok()?;
        parts.next()?;
        let path = parts.next()?;
        if !path.starts_with('/') {
            return None;
        }
        seen = true;
        agent |= path.split('/').any(|p| p == "app-t3code-agents.slice");
    }
    seen.then_some(agent)
}

fn session(proc: &Path, caller: u32, policy: Policy, env: impl Fn(&str) -> Option<OsString>) -> Option<bool> {
    let mut pid = caller;
    if AGENT_ENV
        .iter()
        .copied()
        .chain(["CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_ENTRYPOINT", "CODEX_SESSION_ID", "GEMINI_CLI", "CURSOR_AGENT"])
        .any(|key| env(key).is_some_and(|value| !value.is_empty()))
    {
        return Some(true);
    }
    let cgroup = fs::read_to_string(proc.join(pid.to_string()).join("cgroup")).ok()?;
    if cgroup_is_agent(&cgroup)? {
        return Some(true);
    }
    for _ in 0..64 {
        let process = Process::read(proc, pid)?;
        if pid == caller && policy != Policy::Standard && process.tty == 0 {
            return Some(true);
        }
        if harness(&process.command) || command_is_agent(&proc.join(pid.to_string()).join("cmdline"))? {
            return Some(true);
        }
        if Process::read(proc, pid)? != process {
            return None;
        }
        if process.parent == 0 {
            return (pid == 1).then_some(false);
        }
        pid = process.parent;
    }
    None
}

pub(super) fn agent(policy: Policy) -> bool {
    session(Path::new("/proc"), std::process::id(), policy, |name| env::var_os(name)).unwrap_or(true)
}

pub(super) fn operator() -> bool {
    operator_context(
        rustix::process::getuid().as_raw(),
        rustix::process::geteuid().as_raw(),
        [io::stdin().is_terminal(), io::stdout().is_terminal(), io::stderr().is_terminal()],
        agent(Policy::Boat),
        Process::read(Path::new("/proc"), std::process::id()).as_ref(),
    )
}

fn operator_context(uid: u32, euid: u32, terminals: [bool; 3], agent: bool, process: Option<&Process>) -> bool {
    uid == euid && terminals.into_iter().all(|tty| tty) && !agent && process.is_some_and(Process::in_foreground)
}

#[cfg(test)]
mod tests;
