//! The shape of an agent's `boat new`: the options that decide what sandbox it gets, so two
//! requests with the same shape can share one pooled sandbox.

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Options of `boat new` that take a value.
const VALUE_OPTIONS: [&str; 19] = [
    "--ttl",
    "-e",
    "--env",
    "--environment",
    "--type",
    "--setup-file",
    "--from",
    "--count",
    "--name",
    "--visibility",
    "--host",
    "--file",
    "--network",
    "--allow",
    "--inbound",
    "--allow-from",
    "--api-url",
    "--org",
    "--hours",
];

/// Options that do not change what sandbox `boat new` makes.
const NOT_SHAPE: [&str; 11] = [
    "--name",
    "--ttl",
    "--hours",
    "--json",
    "--no-update",
    "--fail-fast",
    "--no-auto-stop",
    "--count",
    "--wait",
    "--yes",
    "-y",
];

/// Options that pick another boat account or server, which every boat call of the pool would have
/// to use too, or another machine.
const NOT_SERVED: [&str; 4] = ["--host", "--org", "--personal", "--api-url"];

/// Options whose value can hold an environment variable's value.
const ENV_OPTIONS: [&str; 2] = ["--env", "--environment"];

/// The largest `--setup-file` hashed into a shape; a larger one counts by its path.
const SETUP_FILE_MAX: u64 = 64 * 1024;

/// One option: its name, and its value when it takes one.
pub type Opt = (String, Option<String>);

/// An agent's `boat new` request, reduced to what the pool needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The shape's id: the first 8 hex digits of a SHA-256 over its options.
    pub id: String,
    /// The options that make the shape, sorted, passed to `boat new` when the pool creates one.
    pub options: Vec<Opt>,
    /// `--ttl` in seconds, or `--hours` in seconds, when either is given.
    pub ttl: Option<u64>,
}

/// Why a `boat new` cannot come from the pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

/// Parses the arguments an agent gave `boat new`.
///
/// # Errors
///
/// [`Refused`] for `--count` other than 1, and for `--host`, `--org`, `--personal` and
/// `--api-url`, which the pool does not serve.
pub fn parse(args: &[String]) -> Result<Request, Refused> {
    let pairs = options(args);
    let last = |key: &str| pairs.iter().rev().find(|(k, _)| k == key).and_then(|(_, v)| v.as_deref());
    if last("--count").is_some_and(|n| n != "1") {
        return Err(Refused("new --count".to_owned()));
    }
    let name = |k: &str| k.split_once('=').map_or(k, |(name, _)| name).to_owned();
    if let Some(k) = pairs.iter().map(|(k, _)| name(k)).find(|k| NOT_SERVED.contains(&k.as_str())) {
        return Err(Refused(format!("new {k}")));
    }
    let parse_secs = |v: &str| v.parse::<f64>().ok().filter(|s| s.is_finite() && *s >= 0.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ttl = match (last("--ttl"), last("--hours")) {
        (Some(ttl), _) => parse_secs(ttl).map(|s| s as u64),
        (None, Some(hours)) => parse_secs(hours).map(|h| (h * 3600.0) as u64),
        (None, None) => None,
    };
    let machine = last("--type").map(str::to_owned);
    let mut items: Vec<Opt> =
        pairs.into_iter().filter(|(k, _)| k != "--type" && !NOT_SHAPE.contains(&k.as_str())).collect();
    if let Some(machine) = machine {
        items.push(("--type".into(), Some(machine)));
    }
    items.sort_by(|a, b| (&a.0, a.1.as_deref().unwrap_or("")).cmp(&(&b.0, b.1.as_deref().unwrap_or(""))));
    let keyed: Vec<Value> = items
        .iter()
        .map(|(k, v)| match (k.as_str(), v) {
            ("--setup-file", Some(path)) => {
                json!([k, setup_hash(path).map_or_else(|| json!(path), |h| json!(["sha256", h]))])
            }
            _ => json!([k, v]),
        })
        .collect();
    let digest = Sha256::digest(json!(["new", keyed]).to_string().as_bytes());
    let id = hex(&digest[..4]);
    Ok(Request { id, options: items, ttl })
}

/// How much of `pool.agent.max_running_size` a sandbox with these options takes, in halves of
/// boat's `default` size: what boat bills for its hour, with `xlarge` rounded up. A size this does
/// not know counts as the largest one it does.
#[must_use]
pub fn half_sizes(options: &[Opt]) -> u64 {
    machine_halves(options.iter().rev().find(|(k, _)| k == "--type").and_then(|(_, v)| v.as_deref()))
}

pub(super) fn machine_halves(machine: Option<&str>) -> u64 {
    match machine {
        Some("small") => 1,
        None | Some("default") => 2,
        Some("large") => 4,
        Some(_) => 12,
    }
}

/// `halves` of a size as whole ones, such as `6.5`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn sizes(halves: u64) -> f64 {
    halves as f64 / 2.0
}

/// The options as `boat new` arguments.
#[must_use]
pub fn to_args(options: &[Opt]) -> Vec<String> {
    options.iter().flat_map(|(k, v)| std::iter::once(k.clone()).chain(v.clone())).collect()
}

/// The options as the pool keeps and shows them: an environment option keeps only the variable's
/// name, and an option it does not know keeps only its name.
#[must_use]
pub fn redacted(options: &[Opt]) -> Vec<Opt> {
    options
        .iter()
        .map(|(k, v)| {
            let k = k.split_once('=').map_or(k.as_str(), |(name, _)| name).to_owned();
            let env = ENV_OPTIONS.contains(&k.as_str());
            let v = v.as_ref().map(|v| if env { v.split('=').next().unwrap_or("").to_owned() } else { v.clone() });
            (k, v)
        })
        .collect()
}

/// The options as a short line for `drawbar pool status`, with only the names of environment variables.
#[must_use]
pub fn describe(options: &[Opt]) -> String {
    let parts: Vec<String> = redacted(options)
        .iter()
        .map(|(k, v)| {
            let k = k.trim_start_matches('-');
            v.as_ref().map_or_else(|| k.to_owned(), |v| format!("{k}={v}"))
        })
        .collect();
    if parts.is_empty() { "defaults".to_owned() } else { parts.join(" ") }
}

fn options(args: &[String]) -> Vec<Opt> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            break;
        }
        let joined = arg.starts_with("--").then(|| arg.split_once('=')).flatten();
        if let Some((k, v)) = joined.filter(|(k, _)| VALUE_OPTIONS.contains(k)) {
            out.push((k.to_owned(), Some(v.to_owned())));
        } else if VALUE_OPTIONS.contains(&arg.as_str()) {
            out.push((arg.clone(), Some(args.get(i + 1).cloned().unwrap_or_default())));
            i += 1;
        } else if let Some(v) = arg.strip_prefix("-e").filter(|v| !v.is_empty() && !arg.starts_with("--")) {
            out.push(("-e".to_owned(), Some(v.strip_prefix('=').unwrap_or(v).to_owned())));
        } else if arg.len() > 1 && arg.starts_with('-') {
            out.push((arg.clone(), None));
        }
        i += 1;
    }
    for (k, _) in &mut out {
        if k == "-e" {
            "--env".clone_into(k);
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn setup_hash(path: &str) -> Option<String> {
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    file.take(SETUP_FILE_MAX + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= SETUP_FILE_MAX).then(|| hex(&Sha256::digest(&data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sandbox_counts_by_what_its_size_costs() {
        let halves = |args: &[&str]| half_sizes(&req(args).unwrap().options);
        assert_eq!(["small", "default", "large", "xlarge", "huge"].map(|t| halves(&["--type", t])), [1, 2, 4, 12, 12]);
        assert_eq!((halves(&[]), halves(&["--type=large", "--from", "golden-widgets"])), (2, 4));
        assert_eq!((sizes(12).to_string(), sizes(13).to_string()), ("6".to_owned(), "6.5".to_owned()));
    }

    fn req(args: &[&str]) -> Result<Request, Refused> {
        parse(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn options_that_do_not_change_the_sandbox_share_a_shape() {
        let a = req(&["--type", "large", "--from", "golden-widgets", "--json"]).unwrap();
        let b = req(&["--from=golden-widgets", "--name", "mine", "--ttl", "600", "--type", "large"]).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(a.options, b.options);
        assert_eq!(a.id.len(), 8);
        assert_eq!(b.ttl, Some(600));
        assert_ne!(a.id, req(&["--type", "small", "--from", "golden-widgets"]).unwrap().id);
        assert_ne!(req(&[]).unwrap().id, req(&["--no-env"]).unwrap().id);
    }

    #[test]
    fn env_flags_are_one_option_and_describe_hides_values() {
        let a = req(&["-e", "TOKEN=secret", "--type", "large"]).unwrap();
        let b = req(&["--env", "TOKEN=secret", "--type", "large"]).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(describe(&a.options), "env=TOKEN type=large");
        assert_eq!(describe(&[]), "defaults");
        assert_eq!(to_args(&a.options), ["--env", "TOKEN=secret", "--type", "large"]);
        assert_eq!(to_args(&redacted(&a.options)), ["--env", "TOKEN", "--type", "large"]);
        for args in [
            &["-eTOKEN=secret"][..],
            &["-e=TOKEN=secret"],
            &["--env=TOKEN=secret"],
            &["--environment", "TOKEN=secret"],
            &["--environment=TOKEN=secret"],
            &["--unknown=TOKEN=secret"],
        ] {
            let kept = redacted(&req(args).unwrap().options);
            assert!(!format!("{kept:?}").contains("secret"), "{args:?} kept {kept:?}");
            assert!(!describe(&req(args).unwrap().options).contains("secret"), "{args:?}");
        }
        assert_eq!(req(&["-eTOKEN=secret"]).unwrap().id, req(&["-e", "TOKEN=secret"]).unwrap().id);
    }

    #[test]
    fn hours_become_a_ttl_and_bad_numbers_none() {
        let request = req(&["--hours", "1.5", "--type", "large", "--type=default"]).unwrap();
        assert_eq!(request.ttl, Some(5400));
        assert_eq!(to_args(&request.options), ["--type", "default"]);
        assert_eq!(half_sizes(&request.options), 2);
        assert_eq!(req(&["--ttl", "soon"]).unwrap().ttl, None);
        assert_eq!(req(&[]).unwrap().ttl, None);
    }

    #[test]
    fn refuses_what_the_pool_does_not_serve() {
        assert_eq!(req(&["--count", "3"]), Err(Refused("new --count".to_owned())));
        assert_eq!(req(&["--host", "x"]), Err(Refused("new --host".to_owned())));
        for (args, flag) in [
            (&["--org", "acme"][..], "--org"),
            (&["--org=acme"], "--org"),
            (&["--personal"], "--personal"),
            (&["--personal=yes"], "--personal"),
            (&["--api-url", "https://boat.example"], "--api-url"),
        ] {
            assert_eq!(req(args), Err(Refused(format!("new {flag}"))), "{args:?}");
        }
        assert!(req(&["--count", "1"]).is_ok());
    }

    #[test]
    fn a_setup_file_counts_by_its_contents() {
        let dir = std::env::temp_dir().join(format!("drawbar-shape-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (one, two) = (dir.join("one.sh"), dir.join("two.sh"));
        std::fs::write(&one, "echo hi\n").unwrap();
        std::fs::write(&two, "echo hi\n").unwrap();
        let shape = |p: &std::path::Path| req(&["--setup-file", p.to_str().unwrap()]).unwrap().id;
        assert_eq!(shape(&one), shape(&two));
        std::fs::write(&two, "echo bye\n").unwrap();
        assert_ne!(shape(&one), shape(&two));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
