//! What a program that manages drawbar reads: `drawbar components`, and the one JSON object that
//! `install --json` and `update --json` print. See ADR 0054.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;

/// What `components --json` says this drawbar can do for a program that manages it.
pub const CAPABILITIES: [&str; 4] = ["install-plan", "strict-update", "bound-source", "doctor"];
const USAGE: &str = "\
Usage: drawbar components --json

Prints the managed install and update protocol this drawbar speaks, for a
program that installs or updates it: the schema, this version and its
capabilities. Reads no file and no network. A drawbar without this command has
no managed protocol; run its `drawbar update` once to get one that does.";

/// Runs `drawbar components`.
pub fn components(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = args.into_iter().collect();
    match args.as_slice() {
        [arg] if arg == "--json" => {
            println!(
                "{}",
                serde_json::json!({ "schema": 1, "version": crate::version(), "capabilities": CAPABILITIES })
            );
            ExitCode::SUCCESS
        }
        [arg] if arg == "--help" || arg == "-h" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Why a managed install stopped: the code its JSON result carries, and the line for stderr.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) reason: &'static str,
    pub(crate) message: String,
}

impl Refusal {
    pub(crate) fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self { reason, message: message.into() }
    }
}

impl From<String> for Refusal {
    fn from(message: String) -> Self {
        Self::new("preflight", message)
    }
}

/// The caller's stdout, kept for the JSON result while everything else this process and its children
/// print goes to stderr.
pub(crate) struct Report(File);

impl Report {
    pub(crate) fn open() -> io::Result<Self> {
        let stdout = io::stdout();
        stdout.lock().flush()?;
        let file = File::from(rustix::io::fcntl_dupfd_cloexec(stdout.as_fd(), 3)?);
        rustix::stdio::dup2_stdout(io::stderr())?;
        Ok(Self(file))
    }

    pub(crate) fn send(&mut self, value: &serde_json::Value) -> io::Result<()> {
        writeln!(self.0, "{value}")
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        let _ = io::stdout().flush();
        let _ = rustix::stdio::dup2_stdout(&self.0);
    }
}

pub(crate) fn digest(path: &Path) -> Result<String, String> {
    crate::build_git::sha256_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}
