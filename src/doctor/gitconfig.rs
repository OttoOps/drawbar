//! The shared git config: `init.defaultRefFormat` and `core.fsmonitor` as git reads them outside
//! any repository, from the system and global config files and the files they include.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use super::{Check, Context, git_config_reader};

/// The variable that overrides `init.defaultRefFormat` for `git init` and `git clone`.
pub const REF_FORMAT_ENV: &str = "GIT_DEFAULT_REF_FORMAT";
/// The fix for an `init.defaultRefFormat` other than `files`.
pub const REF_FORMAT_FIX: &str = "run `git config --global init.defaultRefFormat files`";

/// `init.defaultRefFormat` is `files`, and the shared config leaves `core.fsmonitor` off.
#[must_use]
pub fn checks(ctx: &Context<'_>) -> Vec<Check> {
    let Some(git) = ctx.real_git() else {
        let why = "no real git resolves to read the git config";
        return vec![Check::skip("gitconfig.ref-format", why), Check::skip("gitconfig.fsmonitor", why)];
    };
    match values(&git.path, "init.defaultRefFormat", None) {
        Err(err) => vec![Check::fail("gitconfig.read", err, "correct the git config file that the error names")],
        Ok(found) => vec![ref_format(ctx, &found), fsmonitor(&git.path)],
    }
}

fn ref_format(ctx: &Context<'_>, found: &[(Option<PathBuf>, String)]) -> Check {
    const ID: &str = "gitconfig.ref-format";
    if let Some(value) = (ctx.var)(REF_FORMAT_ENV).filter(|v| v != "files") {
        return Check::fail(
            ID,
            format!(
                "{REF_FORMAT_ENV}={} overrides init.defaultRefFormat for new repositories",
                value.to_string_lossy()
            ),
            format!("unset {REF_FORMAT_ENV} where it is set, such as your shell profile"),
        );
    }
    match found.last() {
        Some((_, value)) if value == "files" => Check::ok(ID, "init.defaultRefFormat is files"),
        Some((origin, value)) => Check::fail(
            ID,
            format!(
                "init.defaultRefFormat is {value}{}; linked worktrees need files to avoid reftable lock errors",
                from(origin.as_deref())
            ),
            origin.as_deref().map_or_else(
                || REF_FORMAT_FIX.to_owned(),
                |file| format!("run `git config --file {} init.defaultRefFormat files`", shell_quote(file)),
            ),
        ),
        None => Check::warn(
            ID,
            "init.defaultRefFormat is not set, so new repositories take git's default ref format",
            REF_FORMAT_FIX,
        ),
    }
}

fn fsmonitor(git: &Path) -> Check {
    const ID: &str = "gitconfig.fsmonitor";
    match values(git, "core.fsmonitor", Some("--type=bool-or-str")) {
        Err(err) => Check::skip(ID, err),
        Ok(found) => match found.last() {
            Some((origin, value)) if !is_false(value) => {
                let fix = match origin {
                    Some(file) => format!("run `git config --file {} --unset-all core.fsmonitor`", shell_quote(file)),
                    None => "remove core.fsmonitor from the git config that sets it".to_owned(),
                };
                Check::warn(
                    ID,
                    format!(
                        "core.fsmonitor={value}{}, so every repository starts an fsmonitor daemon, and older \
                         gits that share the file may fail; the shim turns it on per repository",
                        from(origin.as_deref())
                    ),
                    fix,
                )
            }
            _ => Check::ok(ID, "the global and system git config do not turn core.fsmonitor on"),
        },
    }
}

fn from(origin: Option<&Path>) -> String {
    origin.map_or_else(String::new, |file| format!(" in {}", file.display()))
}

fn is_false(value: &str) -> bool {
    value == "false"
}

/// Quotes `path` for a POSIX shell when it holds anything but plain path characters.
#[must_use]
pub fn shell_quote(path: &Path) -> String {
    let shown = path.display().to_string();
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+@%,:=".contains(c);
    if shown.chars().all(safe) { shown } else { format!("'{}'", shown.replace('\'', r"'\''")) }
}

/// Each value of `key` that git reads outside any repository, in order, with the file it came from
/// when it came from a file. `kind` is a `--type=` option that canonicalizes the values.
///
/// # Errors
///
/// A message when git cannot run or cannot read its config.
pub fn values(git: &Path, key: &str, kind: Option<&str>) -> Result<Vec<(Option<PathBuf>, String)>, String> {
    let output = git_config_reader(git)
        .args(["config", "--includes", "--show-origin", "--null"])
        .args(kind)
        .args(["--get-all", key])
        .output()
        .map_err(|err| format!("cannot run {}: {err}", git.display()))?;
    match output.status.code() {
        Some(0) => Ok(parse_origins(&output.stdout)),
        Some(1) => Ok(Vec::new()),
        _ => Err(format!(
            "cannot read {key}: {}",
            String::from_utf8_lossy(&output.stderr).trim_end().trim_start_matches("fatal: ")
        )),
    }
}

/// Parses `git config --show-origin --null` output: an origin and a value, each ended by NUL.
#[must_use]
pub fn parse_origins(stdout: &[u8]) -> Vec<(Option<PathBuf>, String)> {
    let mut fields = stdout.split(|&b| b == 0);
    let mut out = Vec::new();
    while let (Some(origin), Some(value)) = (fields.next(), fields.next()) {
        let file = origin.strip_prefix(b"file:").map(|path| PathBuf::from(OsString::from_vec(path.to_vec())));
        out.push((file, String::from_utf8_lossy(value).into_owned()));
    }
    out
}
