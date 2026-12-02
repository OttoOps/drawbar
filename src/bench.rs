//! `drawbar bench`: how much time the shim adds to a git call.
//!
//! Bench runs `git --version` and `git status --porcelain` many times each, once through the real
//! git the shim resolves and once through the installed `~/.local/bin/git` shim, and reports the
//! median and p95 wall time of each and the overhead, shim minus direct. Both run in the benchmark
//! repository with this process's environment, so the shim adds what it adds for an agent there:
//! resolving the real git, reading the config, the auto-GC guard and any `core.fsmonitor` flags.
//!
//! Each round runs every command both ways, alternating which goes first, so drift in machine load
//! falls on both sides. Warmup rounds run first and are not counted.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::install::Layout;
use crate::output;
use crate::resolve::{self, RealGit, Resolver};

/// Exit status when the benchmark could not run.
pub const FAILED: u8 = 1;
/// Exit status for a bad argument.
pub const USAGE_ERROR: u8 = 2;
/// Counted runs of each command each way when `--iterations` is not given.
pub const DEFAULT_ITERATIONS: u32 = 50;
/// Uncounted runs of each command each way when `--warmup` is not given.
pub const DEFAULT_WARMUP: u32 = 5;
/// The largest `--iterations` or `--warmup` accepted.
pub const MAX_RUNS: u32 = 10_000;
/// The git commands timed, each as its arguments.
pub const COMMANDS: [&[&str]; 2] = [&["--version"], &["status", "--porcelain"]];

/// The subcommand's help text.
pub const USAGE: &str = "\
Usage: drawbar bench [--repo <path>] [--iterations <n>] [--warmup <n>] [--json]

Times git --version and git status --porcelain run directly with the real git
and run through the ~/.local/bin/git shim, and reports the median and p95 of
each and the overhead, shim minus direct. Both run in the repository with the
same environment. Rounds alternate which runs first, and warmup rounds are not
counted.

Options:
  --repo <path>       The repository to run git status in [default: the
                      current directory]
  --iterations <n>    Counted runs of each command each way, 1 to 10000
                      [default: 50]
  --warmup <n>        Uncounted runs before them, 0 to 10000 [default: 5]
  --json              Print one JSON object instead of text
  -h, --help          Print this help message

Exit status: 0 when the report was printed; 1 when the shim is not installed,
no real git resolves, the path is not a git repository, or a timed git command
failed; 2 for a bad argument.";

/// The arguments `drawbar bench` takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// `--repo`, or `None` for the current directory.
    pub repo: Option<PathBuf>,
    /// `--iterations`.
    pub iterations: u32,
    /// `--warmup`.
    pub warmup: u32,
    /// `--json` and `--help`.
    pub report: output::Options,
}

impl Default for Options {
    fn default() -> Self {
        Self { repo: None, iterations: DEFAULT_ITERATIONS, warmup: DEFAULT_WARMUP, report: output::Options::default() }
    }
}

impl Options {
    /// Parses the arguments after `bench`. A value follows its flag as the next argument or after
    /// `=`.
    ///
    /// # Errors
    ///
    /// A message naming the bad argument.
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self, String> {
        let mut out = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = split_flag(&arg);
            let mut value = |name: &str| inline.clone().or_else(|| args.next()).ok_or(format!("{name} needs a value"));
            match flag.as_deref() {
                Some("--repo") => out.repo = Some(PathBuf::from(value("--repo")?)),
                Some("--iterations") => out.iterations = count("--iterations", &value("--iterations")?, 1)?,
                Some("--warmup") => out.warmup = count("--warmup", &value("--warmup")?, 0)?,
                Some(_) if inline.is_none() => {
                    out.report = merge(out.report, output::Options::parse([arg])?);
                }
                _ => return Err(format!("unknown argument '{}'", arg.to_string_lossy())),
            }
        }
        Ok(out)
    }
}

fn split_flag(arg: &OsStr) -> (Option<String>, Option<OsString>) {
    let Some(text) = arg.to_str() else { return (None, None) };
    match text.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (Some(flag.to_owned()), Some(OsString::from(value))),
        _ => (Some(text.to_owned()), None),
    }
}

fn count(name: &str, raw: &OsStr, min: u32) -> Result<u32, String> {
    raw.to_str()
        .and_then(|text| text.parse::<u32>().ok())
        .filter(|n| (min..=MAX_RUNS).contains(n))
        .ok_or_else(|| format!("{name} takes a whole number from {min} to {MAX_RUNS}, not '{}'", raw.to_string_lossy()))
}

const fn merge(a: output::Options, b: output::Options) -> output::Options {
    output::Options { json: a.json || b.json, help: a.help || b.help }
}

/// Runs `drawbar bench` with the arguments after the subcommand.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("drawbar: {message} (run `drawbar bench --help`)");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    if options.report.help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    match Setup::find(var, options.repo.as_deref()).and_then(|setup| setup.bench(options.iterations, options.warmup)) {
        Ok(report) => {
            if options.report.json {
                output::print_json(&report.to_json());
            } else {
                print!("{}", report.render());
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("drawbar: {message}");
            ExitCode::from(FAILED)
        }
    }
}

/// The two gits to compare and where to run them.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The real git the shim resolves.
    pub real_git: RealGit,
    /// The installed shim, `~/.local/bin/git`.
    pub shim: PathBuf,
    /// The directory the commands run in.
    pub dir: PathBuf,
    /// The repository's working tree, as git reports it.
    pub repo: PathBuf,
}

impl Setup {
    /// Finds the shim and the real git from an environment lookup that treats empty values as unset,
    /// and checks that `repo`, else the working directory, is inside a git working tree.
    ///
    /// # Errors
    ///
    /// A message naming what is missing and how to fix it.
    pub fn find(var: impl Fn(&str) -> Option<OsString>, repo: Option<&Path>) -> Result<Self, String> {
        let layout = Layout::from_lookup(&var)?;
        let shim = layout.bin.join("git");
        if !resolve::is_drawbar_binary(&shim) {
            return Err(format!("{} is not the drawbar shim; run `drawbar install` first", shim.display()));
        }
        let real_git = Resolver::from_lookup(&var).resolve().map_err(|err| crate::shim::diagnostic(&err))?;
        let dir = match repo {
            Some(path) => {
                std::path::absolute(path).map_err(|err| format!("cannot resolve {}: {err}", path.display()))?
            }
            None => std::env::current_dir().map_err(|err| format!("cannot read the current directory: {err}"))?,
        };
        if !dir.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
        let top = Command::new(&real_git.path)
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|err| format!("cannot run {}: {err}", real_git.path.display()))?;
        if !top.status.success() {
            return Err(format!("{} is not inside a git working tree; pass --repo <path>", dir.display()));
        }
        let repo = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim_end_matches('\n'));
        Ok(Self { real_git, shim, dir, repo })
    }

    /// Times each of [`COMMANDS`] both ways.
    ///
    /// # Errors
    ///
    /// A message naming the git command that failed to start or exited non-zero.
    pub fn bench(&self, iterations: u32, warmup: u32) -> Result<Report, String> {
        let mut samples: Vec<[Vec<Duration>; 2]> = COMMANDS.iter().map(|_| [Vec::new(), Vec::new()]).collect();
        for round in 0..warmup + iterations {
            for (args, [direct, shim]) in COMMANDS.iter().zip(&mut samples) {
                let gits = [(&self.real_git.path, &mut *direct), (&self.shim, &mut *shim)];
                let ordered = if round % 2 == 0 { gits } else { swap(gits) };
                for (git, times) in ordered {
                    let took = self.time(git, args)?;
                    if round >= warmup {
                        times.push(took);
                    }
                }
            }
        }
        let commands = COMMANDS
            .iter()
            .zip(samples)
            .map(|(args, [direct, shim])| Timing { args, direct: Stats::of(direct), shim: Stats::of(shim) })
            .collect();
        Ok(Report { version: crate::version(), setup: self.clone(), iterations, warmup, commands })
    }

    fn time(&self, git: &Path, args: &[&str]) -> Result<Duration, String> {
        let mut cmd = Command::new(git);
        cmd.args(args).current_dir(&self.dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        let start = Instant::now();
        let out = cmd.output().map_err(|err| format!("cannot run {}: {err}", git.display()))?;
        let took = start.elapsed();
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("`{} {}` failed ({}): {}", git.display(), args.join(" "), out.status, stderr.trim()));
        }
        Ok(took)
    }
}

fn swap<T>([a, b]: [T; 2]) -> [T; 2] {
    [b, a]
}

/// The median and p95 of one set of runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// The median: the middle run, or the mean of the two middle runs.
    pub median: Duration,
    /// The 95th percentile by nearest rank.
    pub p95: Duration,
}

impl Stats {
    /// The stats of `runs`, which must not be empty.
    #[must_use]
    pub fn of(mut runs: Vec<Duration>) -> Self {
        assert!(!runs.is_empty(), "no runs to summarize");
        runs.sort_unstable();
        let n = runs.len();
        let median = if n % 2 == 1 { runs[n / 2] } else { (runs[n / 2 - 1] + runs[n / 2]) / 2 };
        let rank = (n * 95).div_ceil(100).max(1);
        Self { median, p95: runs[rank - 1] }
    }
}

/// One command's results.
#[derive(Debug, Clone)]
pub struct Timing {
    /// The git arguments.
    pub args: &'static [&'static str],
    /// Run with the real git.
    pub direct: Stats,
    /// Run through the shim.
    pub shim: Stats,
}

impl Timing {
    /// Shim minus direct, in microseconds, for the median and the p95.
    #[must_use]
    pub fn overhead_us(&self) -> (i64, i64) {
        (micros(self.shim.median) - micros(self.direct.median), micros(self.shim.p95) - micros(self.direct.p95))
    }
}

fn micros(d: Duration) -> i64 {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

/// Everything `drawbar bench` reports.
#[derive(Debug, Clone)]
pub struct Report {
    /// This drawbar's version.
    pub version: &'static str,
    /// What was compared, and where.
    pub setup: Setup,
    /// Counted runs of each command each way.
    pub iterations: u32,
    /// Uncounted runs before them.
    pub warmup: u32,
    /// One entry per command in [`COMMANDS`].
    pub commands: Vec<Timing>,
}

impl Report {
    /// The report as one JSON object. Times are whole microseconds.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let stats = |s: Stats| json!({ "median_us": micros(s.median), "p95_us": micros(s.p95) });
        let commands: Vec<Value> = self
            .commands
            .iter()
            .map(|timing| {
                let (median, p95) = timing.overhead_us();
                json!({
                    "command": format!("git {}", timing.args.join(" ")),
                    "direct": stats(timing.direct),
                    "shim": stats(timing.shim),
                    "overhead": { "median_us": median, "p95_us": p95 },
                })
            })
            .collect();
        json!({
            "version": self.version,
            "real_git": {
                "path": output::path(&self.setup.real_git.path),
                "version": self.setup.real_git.version.to_string(),
            },
            "shim": output::path(&self.setup.shim),
            "repo": output::path(&self.setup.repo),
            "iterations": self.iterations,
            "warmup": self.warmup,
            "commands": commands,
        })
    }

    /// The report as text, one section per command.
    #[must_use]
    pub fn render(&self) -> String {
        let setup = &self.setup;
        let mut out = format!("drawbar bench {}\n\n", self.version);
        let _ = writeln!(out, "real git  {} (git {})", setup.real_git.path.display(), setup.real_git.version);
        let _ = writeln!(out, "shim      {}", setup.shim.display());
        let _ = writeln!(out, "repo      {}", setup.repo.display());
        let _ = writeln!(out, "runs      {} of each command each way, after {} warmup", self.iterations, self.warmup);
        for timing in &self.commands {
            let (median, p95) = timing.overhead_us();
            let _ = writeln!(out, "\ngit {}", timing.args.join(" "));
            let _ =
                writeln!(out, "  direct    median {:>9}  p95 {:>9}", ms(timing.direct.median), ms(timing.direct.p95));
            let _ = writeln!(out, "  shim      median {:>9}  p95 {:>9}", ms(timing.shim.median), ms(timing.shim.p95));
            let _ = writeln!(out, "  overhead  median {:>9}  p95 {:>9}", signed_ms(median), signed_ms(p95));
        }
        out
    }
}

fn ms(d: Duration) -> String {
    us_as_ms(micros(d))
}

fn signed_ms(us: i64) -> String {
    if us < 0 { us_as_ms(us) } else { format!("+{}", us_as_ms(us)) }
}

fn us_as_ms(us: i64) -> String {
    let sign = if us < 0 { "-" } else { "" };
    let abs = us.unsigned_abs();
    format!("{sign}{}.{:03} ms", abs / 1000, abs % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(list: &[&str]) -> Result<Options, String> {
        Options::parse(list.iter().map(OsString::from))
    }

    fn ms_list(list: &[u64]) -> Vec<Duration> {
        list.iter().map(|&n| Duration::from_millis(n)).collect()
    }

    #[test]
    fn parses_bench_flags() {
        assert_eq!(parse(&[]), Ok(Options::default()));
        let all = parse(&["--repo", "/srv/acme/widgets", "--iterations", "7", "--warmup=0", "--json"]).unwrap();
        assert_eq!(all.repo.as_deref(), Some(Path::new("/srv/acme/widgets")));
        assert_eq!((all.iterations, all.warmup, all.report.json, all.report.help), (7, 0, true, false));
        assert_eq!(parse(&["--repo=widgets", "-h"]).unwrap().repo.as_deref(), Some(Path::new("widgets")));
        assert!(parse(&["--help"]).unwrap().report.help);
    }

    #[test]
    fn rejects_bad_bench_flags() {
        assert_eq!(parse(&["--repo"]), Err("--repo needs a value".to_owned()));
        assert_eq!(
            parse(&["--iterations", "0"]),
            Err("--iterations takes a whole number from 1 to 10000, not '0'".to_owned())
        );
        assert!(parse(&["--iterations", "10001"]).is_err());
        assert!(parse(&["--warmup", "-1"]).is_err());
        assert!(parse(&["--iterations=many"]).is_err());
        assert_eq!(parse(&["--json=yes"]), Err("unknown argument '--json=yes'".to_owned()));
        assert_eq!(parse(&["status"]), Err("unknown argument 'status'".to_owned()));
    }

    #[test]
    fn stats_take_the_median_and_nearest_rank_p95() {
        assert_eq!(Stats::of(ms_list(&[5])), Stats { median: Duration::from_millis(5), p95: Duration::from_millis(5) });
        let odd = Stats::of(ms_list(&[3, 1, 2]));
        assert_eq!((odd.median, odd.p95), (Duration::from_millis(2), Duration::from_millis(3)));
        let even = Stats::of(ms_list(&[4, 1, 3, 2]));
        assert_eq!(even.median, Duration::from_micros(2500));
        let hundred = Stats::of((1..=100).rev().map(Duration::from_millis).collect());
        assert_eq!(hundred.p95, Duration::from_millis(95));
        let twenty = Stats::of((1..=20).map(Duration::from_millis).collect());
        assert_eq!(twenty.p95, Duration::from_millis(19));
    }

    #[test]
    fn overhead_is_shim_minus_direct() {
        let timing = Timing {
            args: COMMANDS[0],
            direct: Stats { median: Duration::from_micros(1200), p95: Duration::from_micros(2000) },
            shim: Stats { median: Duration::from_micros(1700), p95: Duration::from_micros(1900) },
        };
        assert_eq!(timing.overhead_us(), (500, -100));
        assert_eq!(signed_ms(500), "+0.500 ms");
        assert_eq!(signed_ms(2), "+0.002 ms");
        assert_eq!(signed_ms(0), "+0.000 ms");
        assert_eq!(signed_ms(-1100), "-1.100 ms");
        assert_eq!(ms(Duration::from_nanos(1_234_999)), "1.234 ms");
    }
}
