//! Output shared by the reporting subcommands (`status`, `doctor`, `bench`): the `--json` and
//! `--help` flags, and JSON printing.
//!
//! Each subcommand builds a [`serde_json::Value`] for `--json` and prints it with [`print_json`]:
//! one pretty-printed object on stdout. Paths go in as strings through [`path`], so a path that is
//! not UTF-8 shows its bytes lossily rather than failing the report.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;

use serde_json::Value;

/// The flags every reporting subcommand takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// `--json`.
    pub json: bool,
    /// `-h` or `--help`.
    pub help: bool,
}

impl Options {
    /// Parses arguments that may only be `--json`, `-h` and `--help`.
    ///
    /// # Errors
    ///
    /// A message naming the first other argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut out = Self::default();
        for arg in args {
            match arg.to_str() {
                Some("--json") => out.json = true,
                Some("-h" | "--help") => out.help = true,
                _ => return Err(format!("unknown argument '{}'", arg.to_string_lossy())),
            }
        }
        Ok(out)
    }
}

/// A path as a JSON string.
#[must_use]
pub fn path(path: &Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

/// Prints `value` on stdout as pretty JSON and a newline. A closed stdout is not an error.
pub fn print_json(value: &Value) {
    let mut stdout = io::stdout().lock();
    if serde_json::to_writer_pretty(&mut stdout, value).is_ok() {
        let _ = writeln!(stdout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    fn parse(list: &[&str]) -> Result<Options, String> {
        Options::parse(list.iter().map(OsString::from))
    }

    #[test]
    fn parses_report_flags() {
        assert_eq!(parse(&[]), Ok(Options::default()));
        assert_eq!(parse(&["--json"]), Ok(Options { json: true, help: false }));
        assert_eq!(parse(&["-h", "--json"]), Ok(Options { json: true, help: true }));
        assert_eq!(parse(&["--help"]), Ok(Options { json: false, help: true }));
        assert_eq!(parse(&["--jsn"]), Err("unknown argument '--jsn'".to_owned()));
        assert_eq!(parse(&["status"]), Err("unknown argument 'status'".to_owned()));
    }

    #[test]
    fn paths_become_strings_even_when_not_utf8() {
        assert_eq!(path(Path::new("/srv/acme/widgets")), Value::String("/srv/acme/widgets".to_owned()));
        let odd = Path::new(OsStr::from_bytes(b"/srv/caf\xff"));
        assert_eq!(path(odd), Value::String("/srv/caf\u{fffd}".to_owned()));
    }
}
