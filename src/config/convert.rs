//! The move of cargo-lane's old `key=value` config into drawbar's config file, which `drawbar
//! install` makes once (ADR 0041): each key goes to `[lane.cargo]`, or to the `[pool]` key that
//! took it over ([`super::lane::settings`]).
//!
//! The old file is read the way cargo-lane read it. A key the new file already sets keeps the new
//! file's value, and a key drawbar would not accept stays behind with the reason. The new text adds
//! lines and changes none: a key goes under its table's header when the file has one, or into a
//! table appended at the end. Nothing is written unless the result parses with every moved key
//! holding the value it was moved with.

use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use super::lane::{decimal_text, insert, lookup, settings};
use super::{Config, ConfigError, MAX_CONFIG_BYTES, parse_table, syntax_error};

/// cargo-lane's old config file, below the config directory.
pub const OLD_FILE: &str = "cargo-lane/config";
/// The suffix the old file is renamed with once its keys moved.
pub const MOVED_SUFFIX: &str = ".moved-to-drawbar";

/// The keys cargo-lane's old reader read as a whole number of up to 9 digits with this minimum, and
/// replaced with its default otherwise.
const DEFAULTED: [(&str, u64); 10] = [
    ("pool_hot_idle", 0),
    ("pool_ttl", 1),
    ("pool_retire_age", 1),
    ("pool_stopped_retire", 1),
    ("pool_disk_wipe_pct", 0),
    ("pool_start_reserve", 0),
    ("pool_wait", 0),
    ("pool_resume_window_hours", 0),
    ("pool_resume_min_runs", 1),
    ("seed_timeout", 1),
];

/// The name the old file at `old` takes once its keys moved.
#[must_use]
pub fn moved_path(old: &Path) -> PathBuf {
    let mut moved = old.as_os_str().to_owned();
    moved.push(MOVED_SUFFIX);
    PathBuf::from(moved)
}

/// Whether the old file at `old` still holds cargo-lane's settings: it is there, and drawbar has not
/// moved one before. Until `drawbar install` moves it, the lane reads it the way cargo-lane did.
#[must_use]
pub fn waiting(old: &Path) -> bool {
    fs::metadata(old).is_ok() && moved_path(old).symlink_metadata().is_err()
}

/// What happened to one key of the old file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// It moved to these keys.
    Moved(Vec<&'static str>),
    /// The new file already sets this key, so its value stays.
    Kept(&'static str),
    /// drawbar does not know it.
    Unknown,
    /// drawbar would not accept its value, for this reason.
    Invalid(String),
    /// It sits on a last line with no newline, which cargo-lane never read.
    Unread,
    /// It could not be placed in the new file; these lines go under these tables by hand.
    ByHand(Vec<(String, String)>),
}

/// One key of the old file and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The key's name in the old file.
    pub name: String,
    /// What happened to it.
    pub what: What,
}

/// The result of [`convert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversion {
    /// The new file's text, when a key moved.
    pub text: Option<String>,
    /// One report per key of the old file, in its order.
    pub reports: Vec<Report>,
}

/// Moves the keys of the old file's text `old` into the new file's text `current`, which is `None`
/// when the new file does not exist.
///
/// # Errors
///
/// The [`ConfigError`] of a `current` that drawbar would ignore, which has to be fixed first, or
/// [`ConfigError::TooLarge`] when the moved keys would take the new text past [`MAX_CONFIG_BYTES`].
pub fn convert(old: &str, current: Option<&str>, home: Option<&Path>) -> Result<Conversion, ConfigError> {
    let current = current.unwrap_or("");
    let table: Table = current.parse().map_err(|err: toml::de::Error| syntax_error(current, &err))?;
    parse_table(&table, home)?;
    let mut reports = Vec::new();
    let mut moving: Vec<(usize, &'static str, Value)> = Vec::new();
    for (name, value, read) in read_old(old) {
        let index = reports.len();
        let what = if read {
            match candidates(&name, &value, home) {
                Ok(found) => {
                    let (kept, rest): (Vec<_>, Vec<_>) =
                        found.into_iter().partition(|(key, _)| lookup(&table, key).is_some());
                    match (kept.first(), rest.is_empty()) {
                        (Some((key, _)), true) => What::Kept(key),
                        _ => {
                            let keys = rest.iter().map(|(key, _)| *key).collect();
                            moving.extend(rest.into_iter().map(|(key, value)| (index, key, value)));
                            What::Moved(keys)
                        }
                    }
                }
                Err(what) => what,
            }
        } else {
            What::Unread
        };
        reports.push(Report { name, what });
    }
    if moving.is_empty() {
        return Ok(Conversion { text: None, reports });
    }
    let text = place(current, &table, &moving, &mut reports);
    let verified = text.as_deref().is_some_and(|text| {
        text.parse::<Table>().ok().is_some_and(|new| {
            parse_table(&new, home).is_ok()
                && moving
                    .iter()
                    .filter(|(index, ..)| matches!(reports[*index].what, What::Moved(_)))
                    .all(|(_, key, value)| lookup(&new, key) == Some(value))
        })
    });
    if !verified {
        for (index, key, value) in &moving {
            by_hand(&mut reports[*index], key, value);
        }
        return Ok(Conversion { text: None, reports });
    }
    let moved = reports.iter().any(|report| matches!(report.what, What::Moved(_)));
    if moved && text.as_ref().is_some_and(|text| text.len() as u64 > MAX_CONFIG_BYTES) {
        return Err(ConfigError::TooLarge);
    }
    Ok(Conversion { text: if moved { text } else { None }, reports })
}

/// The old file's keys in the order they first appear, each with its last value, as cargo-lane's
/// `IFS='=' read -r key value` loop read them, and whether that loop read it: it skips a last line
/// with no newline.
fn read_old(text: &str) -> Vec<(String, String, bool)> {
    let mut out: Vec<(String, String, bool)> = Vec::new();
    let mut lines: Vec<&str> = text.split('\n').collect();
    let unread = lines.pop().filter(|last| !last.is_empty());
    for (line, read) in lines.into_iter().map(|line| (line, true)).chain(unread.map(|line| (line, false))) {
        let (key, rest) = line.split_once('=').unwrap_or((line, ""));
        let key: String = key.chars().filter(|c| !c.is_whitespace()).collect();
        if key.is_empty() || key.starts_with('#') {
            continue;
        }
        let rest = match rest.strip_suffix('=') {
            Some(stem) if !stem.contains('=') => stem,
            _ => rest,
        };
        let value = rest.split('#').next().unwrap_or("").trim();
        let value = value.strip_prefix('"').unwrap_or(value);
        let value = value.strip_suffix('"').unwrap_or(value).to_owned();
        match out.iter_mut().find(|(name, ..)| *name == key) {
            Some(entry) if read => {
                entry.1 = value;
                entry.2 = true;
            }
            Some(_) => {}
            None => out.push((key, value, read)),
        }
    }
    out
}

/// The new keys and values for the old key `name` set to `value`, each one checked as drawbar
/// checks it.
fn candidates(name: &str, value: &str, home: Option<&Path>) -> Result<Vec<(&'static str, Value)>, What> {
    let all = settings(&Config::default());
    let setting = all.iter().find(|setting| setting.name == name).ok_or(What::Unknown)?;
    if let Some((_, min)) = DEFAULTED.iter().find(|(key, _)| *key == name) {
        let digits = (1..=9).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit());
        if !digits || value.parse::<u64>().is_ok_and(|n| n < *min) {
            return Err(What::Invalid(format!(
                "cargo-lane used its default in place of `{value}`, since it needs a whole number of at least {min}, \
                 so the default stays"
            )));
        }
    }
    let found = match name {
        "pool_max" => slots(value)?,
        "scope" => vec![(
            setting.keys[0],
            text(match value {
                "1" => "on",
                "0" => "off",
                other => other,
            }),
        )],
        "mutants_lane_memory_max"
        | "mutants_remote"
        | "mutants_remote_type"
        | "offload"
        | "offload_type"
        | "pool"
        | "snapshot_base"
        | "scope_slice"
        | "status_post"
        | "seed_target" => vec![(setting.keys[0], text(value))],
        "mutants_remote_max_dollars" | "offload_min_load" | "offload_min_mem_avail_gib" => {
            vec![(setting.keys[0], number(value))]
        }
        "offload_repos" | "golden_repos" => {
            vec![(setting.keys[0], Value::Array(value.split_whitespace().map(text).collect()))]
        }
        "mutants_seconds_per_mutant" => vec![(setting.keys[0], seconds_per_mutant(value)?)],
        _ => vec![(setting.keys[0], whole(value))],
    };
    let mut table = Table::new();
    for (key, value) in &found {
        insert(&mut table, key, value.clone());
    }
    parse_table(&table, home).map_err(|err| What::Invalid(err.to_string()))?;
    Ok(found)
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn whole(value: &str) -> Value {
    let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    let stem = value.trim_start_matches('0');
    let parsed = if stem.is_empty() { Some(0) } else { stem.parse::<i64>().ok() };
    parsed.filter(|_| digits).map_or_else(|| text(value), Value::Integer)
}

fn number(value: &str) -> Value {
    if !decimal_text(value) {
        return text(value);
    }
    if value.contains('.') { value.parse().map_or_else(|_| text(value), Value::Float) } else { whole(value) }
}

fn seconds_per_mutant(value: &str) -> Result<Value, What> {
    let mut table = Table::new();
    for item in value.split_whitespace() {
        let (name, seconds) = item.split_once('=').ok_or_else(|| {
            What::Invalid(format!("`{item}` is not NAME=SECONDS, so mutants_seconds_per_mutant needs fixing first"))
        })?;
        if name == "default" || !table.contains_key(name) {
            table.insert(name.to_owned(), number(seconds));
        }
    }
    Ok(Value::Table(table))
}

fn slots(value: &str) -> Result<Vec<(&'static str, Value)>, What> {
    let mut default = None;
    let mut repos = Table::new();
    for item in value.split_whitespace() {
        let (repo, count) = item.rsplit_once(':').map_or((None, item), |(repo, count)| (Some(repo), count));
        if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
            return Err(What::Invalid(format!("`{item}` has no whole number of slots")));
        }
        match repo.map(|repo| (repo, repos.keys().find(|seen| seen.eq_ignore_ascii_case(repo)))) {
            Some((repo, None)) => {
                repos.insert(repo.to_owned(), whole(count));
            }
            Some((repo, Some(seen))) if seen != repo => {
                return Err(What::Invalid(format!(
                    "`{seen}` and `{repo}` name the same repository, since drawbar matches names in any case, \
                     so set pool.cargo.slots and pool.cargo.repo_slots by hand"
                )));
            }
            Some(_) => {}
            None => default = Some(whole(count)),
        }
    }
    let mut out: Vec<(&'static str, Value)> = default.map(|n| ("pool.cargo.slots", n)).into_iter().collect();
    if !repos.is_empty() {
        out.push(("pool.cargo.repo_slots", Value::Table(repos)));
    }
    if out.is_empty() {
        return Err(What::Invalid("it names no slot count, so the default stays".to_owned()));
    }
    Ok(out)
}

fn by_hand(report: &mut Report, key: &str, value: &Value) {
    let (table, leaf) = key.rsplit_once('.').unwrap_or(("", key));
    let line = (table.to_owned(), format!("{} = {}", toml_key(leaf), toml_value(value)));
    match &mut report.what {
        What::ByHand(lines) if lines.contains(&line) => {}
        What::ByHand(lines) => lines.push(line),
        what => *what = What::ByHand(vec![line]),
    }
}

/// A key on its way into the new file: its report's index, the key, and its value.
type Placing<'a> = (usize, &'static str, &'a Value);

/// `current` with the `moving` keys added: under their table's header line when the text has one,
/// else in a table appended at the end, unless the table already exists in another form, which
/// leaves those keys to be added by hand.
fn place(
    current: &str,
    table: &Table,
    moving: &[(usize, &'static str, Value)],
    reports: &mut [Report],
) -> Option<String> {
    let mut groups: Vec<(&str, Vec<Placing<'_>>)> = Vec::new();
    for (index, key, value) in moving {
        let path = key.rsplit_once('.').map_or("", |(path, _)| path);
        match groups.iter_mut().find(|(p, _)| *p == path) {
            Some((_, keys)) => keys.push((*index, key, value)),
            None => groups.push((path, vec![(*index, key, value)])),
        }
    }
    let mut lines: Vec<String> = current.split_inclusive('\n').map(str::to_owned).collect();
    if let Some(last) = lines.last_mut().filter(|last| !last.ends_with('\n')) {
        last.push('\n');
    }
    let mut after: Vec<(usize, String)> = Vec::new();
    let mut appended = String::new();
    for (path, keys) in groups {
        let block: String = keys
            .iter()
            .map(|(_, key, value)| {
                format!("{} = {}\n", toml_key(key.rsplit_once('.').map_or(*key, |(_, leaf)| leaf)), toml_value(value))
            })
            .collect();
        let want: Vec<&str> = path.split('.').collect();
        let headers: Vec<usize> = (0..lines.len()).filter(|&i| header(&lines[i]).is_some_and(|h| h == want)).collect();
        match headers.as_slice() {
            [line] => after.push((*line, block)),
            [] if lookup(table, path).is_none() => appended.push_str(&format!("\n[{path}]\n{block}")),
            _ => {
                for (index, key, value) in keys {
                    by_hand(&mut reports[index], key, value);
                }
            }
        }
    }
    if after.is_empty() && appended.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        out.push_str(line);
        for (_, block) in after.iter().filter(|(at, _)| *at == i) {
            out.push_str(block);
        }
    }
    if out.is_empty() {
        out.push_str(appended.trim_start());
    } else {
        out.push_str(&appended);
    }
    Some(out)
}

/// The table a `[header]` line opens, as its keys, when `line` is one.
fn header(line: &str) -> Option<Vec<String>> {
    let rest = line.trim().strip_prefix('[')?;
    if rest.starts_with('[') {
        return None;
    }
    let mut chars = rest.chars().peekable();
    let mut keys = Vec::new();
    loop {
        while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
        let mut key = String::new();
        match chars.peek()? {
            '"' | '\'' => {
                let quote = chars.next()?;
                loop {
                    match chars.next()? {
                        '\\' if quote == '"' => return None,
                        c if c == quote => break,
                        c => key.push(c),
                    }
                }
            }
            _ => {
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-') {
                    key.push(c);
                }
                if key.is_empty() {
                    return None;
                }
            }
        }
        keys.push(key);
        while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
        match chars.next()? {
            '.' => {}
            ']' => break,
            _ => return None,
        }
    }
    let tail: String = chars.collect();
    let tail = tail.trim();
    (tail.is_empty() || tail.starts_with('#')).then_some(keys)
}

/// `key` as a TOML key: bare when it can be, else quoted.
#[must_use]
pub fn toml_key(key: &str) -> String {
    let bare = !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if bare { key.to_owned() } else { toml_string(key) }
}

/// `value` written as TOML, with tables inline.
#[must_use]
pub fn toml_value(value: &Value) -> String {
    match value {
        Value::String(text) => toml_string(text),
        Value::Integer(n) => n.to_string(),
        Value::Float(n) => format!("{n:?}"),
        Value::Boolean(b) => b.to_string(),
        Value::Datetime(d) => d.to_string(),
        Value::Array(items) => format!("[{}]", items.iter().map(toml_value).collect::<Vec<_>>().join(", ")),
        Value::Table(table) if table.is_empty() => "{}".to_owned(),
        Value::Table(table) => {
            let pairs: Vec<String> =
                table.iter().map(|(key, value)| format!("{} = {}", toml_key(key), toml_value(value))).collect();
            format!("{{ {} }}", pairs.join(", "))
        }
    }
}

fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests;
