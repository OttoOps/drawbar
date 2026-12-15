//! Which requests drawbard seats under the repository key of ADR 0037, and what that key holds.
//!
//! A request is seated under the repository key only with `drawbard.share_worktrees` on, and only
//! when every rule of ADR 0037 holds: its global options, its fetch options, its refspecs, its
//! submodules, its remotes' transports, the repository's hooks, and every config setting and `GIT_*`
//! variable it carries, each of which must be one drawbard knows and none of which may name a file
//! relative to the worktree. The first rule a request fails is its [`Narrow`], which the event log
//! records; the request then keeps ADR 0014's key.
//!
//! The rules on the command line, the config and the environment are pure functions here, and
//! [`eligible`] runs the git queries the others need from the caller's pinned directory.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{Request, path_query, query};
use crate::args;

/// Why a request was left on ADR 0014's key: the first rule of ADR 0037 it failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Narrow {
    /// `drawbard.share_worktrees` is off.
    Disabled,
    /// A global option other than `-c`.
    GlobalOption,
    /// A fetch option outside the list.
    Option,
    /// A refspec that names a destination, or a configured one that writes outside
    /// `refs/remotes/` and `refs/tags/`.
    RefspecDestination,
    /// The fetch could recurse into a submodule.
    Submodules,
    /// A remote that is not on one of git's own transports, or a proxy command.
    Transport,
    /// A hook a fetch can start.
    Hook,
    /// A config setting or `GIT_*` variable drawbard does not know.
    Unclassified,
    /// A value that could name a file relative to the worktree.
    RelativePath,
    /// Seated again after a shared fetch could not answer it.
    Reseated,
    /// drawbard could not read what a rule needs.
    Unread,
}

impl Narrow {
    /// The event log's name for it.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::GlobalOption => "global-option",
            Self::Option => "option",
            Self::RefspecDestination => "refspec-destination",
            Self::Submodules => "submodules",
            Self::Transport => "transport",
            Self::Hook => "hook",
            Self::Unclassified => "unclassified",
            Self::RelativePath => "relative-path",
            Self::Reseated => "reseated",
            Self::Unread => "unread",
        }
    }
}

/// The variables a repository-key request leaves out of its key and out of its fetch, besides the
/// shell bookkeeping drawbard always leaves out.
pub const DEFAULT_IGNORED_ENV: &[&str] = &[
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "GIO_LAUNCHED_DESKTOP_FILE_PID",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
];

const KEPT_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "XDG_CONFIG_HOME",
    "TMPDIR",
    "SHELL",
    "SSH_AUTH_SOCK",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "CURL_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_MESSAGES",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "KRB5CCNAME",
    "GITHUB_TOKEN",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];
const KEPT_PREFIXES: &[&str] = &["GIT_", "GCM_", "GH_"];

/// Whether no ignore list may remove `name`: every `GIT_*` but the editor and pager ones, and the
/// variables ADR 0037 names that git or the programs it starts read.
#[must_use]
pub fn always_kept(name: &[u8]) -> bool {
    if matches!(name, b"GIT_EDITOR" | b"GIT_SEQUENCE_EDITOR" | b"GIT_PAGER") {
        return false;
    }
    let case_free = [b"no_proxy".as_slice(), b"http_proxy", b"https_proxy", b"all_proxy"];
    KEPT_ENV.iter().any(|kept| kept.as_bytes() == name)
        || case_free.iter().any(|kept| kept.eq_ignore_ascii_case(name))
        || KEPT_PREFIXES.iter().any(|prefix| name.starts_with(prefix.as_bytes()))
}

/// Whether `entry`, a variable name or a prefix that ends in `*`, matches `name`.
fn matches_entry(entry: &str, name: &[u8]) -> bool {
    match entry.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix.as_bytes()),
        None => entry.as_bytes() == name,
    }
}

/// The environment a repository-key request's fetch runs with, and its key holds: `env` as
/// [`super::git_env`] leaves it, less [`DEFAULT_IGNORED_ENV`] and the user's `ignore` entries, but
/// never less a variable [`always_kept`] names.
#[must_use]
pub fn repo_env(env: &[(OsString, OsString)], ignore: &[String]) -> Vec<(OsString, OsString)> {
    super::git_env(env)
        .into_iter()
        .filter(|(name, _)| {
            let name = name.as_bytes();
            always_kept(name)
                || !(DEFAULT_IGNORED_ENV.iter().any(|entry| entry.as_bytes() == name)
                    || ignore.iter().any(|entry| matches_entry(entry, name)))
        })
        .collect()
}

/// The fetch as its command line describes it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fetch<'a> {
    /// The repositories, remotes or groups it names.
    pub remotes: Vec<&'a OsStr>,
    /// The refspecs it names.
    pub refspecs: Vec<&'a OsStr>,
    /// Whether the command line turns submodule recursion off (`Some(false)`) or on.
    pub recurse: Option<bool>,
    /// Whether the command line passes a negotiation-tip/restrict/include option.
    pub negotiation: bool,
}

const FLAGS: &[&str] = &[
    "all",
    "multiple",
    "quiet",
    "verbose",
    "progress",
    "force",
    "prune",
    "prune-tags",
    "tags",
    "update-shallow",
    "refetch",
    "atomic",
    "dry-run",
    "write-fetch-head",
    "auto-gc",
    "auto-maintenance",
    "write-commit-graph",
    "show-forced-updates",
    "porcelain",
    "ipv4",
    "ipv6",
];
const VALUED: &[&str] =
    &["filter", "jobs", "negotiation-tip", "negotiation-restrict", "negotiation-include", "server-option"];
const SHORT_FLAGS: &[u8] = b"mqvfpPtn46";
const SHORT_VALUED: &[u8] = b"jo";

/// The index of `fetch` in `args`, when every global option before it is `-c` with its value.
///
/// # Errors
///
/// [`Narrow::GlobalOption`] for any other global option.
pub fn global_options(args: &[OsString]) -> Result<usize, Narrow> {
    let Some((at, _)) = args::parse(args).subcommand else { return Err(Narrow::GlobalOption) };
    let mut words = args[..at].iter();
    while let Some(word) = words.next() {
        if word != "-c" || words.next().is_none() {
            return Err(Narrow::GlobalOption);
        }
    }
    Ok(at)
}

/// Reads the words after `fetch`, accepting only the options ADR 0037 lists, spelled out in full.
///
/// # Errors
///
/// [`Narrow::Option`] for any other option, an abbreviated one or bundled short options.
pub fn fetch_options(words: &[OsString]) -> Result<Fetch<'_>, Narrow> {
    let mut fetch = Fetch::default();
    let mut multiple = false;
    let mut positional: Vec<&OsStr> = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let bytes = word.as_bytes();
        if bytes == b"--" {
            positional.extend(words.by_ref().map(OsString::as_os_str));
            break;
        }
        if let Some(long) = bytes.strip_prefix(b"--") {
            let (name, value) = match long.iter().position(|b| *b == b'=') {
                Some(eq) => (&long[..eq], Some(&long[eq + 1..])),
                None => (long, None),
            };
            let (base, negated) = match name.strip_prefix(b"no-") {
                Some(base) => (base, true),
                None => (name, false),
            };
            let is = |list: &[&str]| list.iter().any(|option| option.as_bytes() == base);
            if base == b"recurse-submodules" {
                fetch.recurse =
                    Some(if negated { false } else { value.is_none_or(|v| maybe_bool(Some(v)) != Some(false)) });
            } else if is(FLAGS) {
                if value.is_some() {
                    return Err(Narrow::Option);
                }
                if base == b"multiple" {
                    multiple = !negated;
                }
            } else if is(VALUED) {
                if negated && value.is_some() {
                    return Err(Narrow::Option);
                }
                if !negated && value.is_none() && words.next().is_none() {
                    return Err(Narrow::Option);
                }
                if !negated && matches!(base, b"negotiation-tip" | b"negotiation-restrict" | b"negotiation-include") {
                    fetch.negotiation = true;
                }
            } else {
                return Err(Narrow::Option);
            }
            continue;
        }
        if let Some(short) = bytes.strip_prefix(b"-").filter(|short| !short.is_empty()) {
            match short {
                [flag] if SHORT_FLAGS.contains(flag) => {
                    if *flag == b'm' {
                        multiple = true;
                    }
                }
                [flag] if SHORT_VALUED.contains(flag) => {
                    if words.next().is_none() {
                        return Err(Narrow::Option);
                    }
                }
                [flag, ..] if SHORT_VALUED.contains(flag) => {}
                _ => return Err(Narrow::Option),
            }
            continue;
        }
        positional.push(word);
    }
    if multiple {
        fetch.remotes = positional;
    } else if let Some((first, rest)) = positional.split_first() {
        fetch.remotes.push(first);
        fetch.refspecs.extend(rest);
    }
    Ok(fetch)
}

/// Whether the config names any `remote.<name>.negotiationRestrict` or
/// `remote.<name>.negotiationInclude` revision/glob.
fn has_negotiation_config(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| {
        matches!(entry.parts(), (b"remote", Some(_), b"negotiationrestrict" | b"negotiationinclude"))
            && entry.value.as_deref().is_none_or(|v| !v.is_empty())
    })
}

/// Whether Git Trace2 is configured to log selected config parameters into trace output.
fn logs_trace2_config(entries: &[Entry], env: &[(OsString, OsString)]) -> bool {
    super::lookup(env, "GIT_TRACE2_CONFIG_PARAMS").is_some_and(|v| !v.is_empty())
        || entries
            .iter()
            .any(|entry| entry.name == b"trace2.configparams" && entry.value.as_deref().is_some_and(|v| !v.is_empty()))
}

/// Whether `config_digest` must retain every `branch.<name>.*` entry verbatim because the fetch
/// can resolve arbitrary branch revisions (negotiation options or config) or emit config entries
/// in Trace2 output.
#[must_use]
pub fn keeps_all_branch_config(fetch: &Fetch<'_>, entries: &[Entry], env: &[(OsString, OsString)]) -> bool {
    fetch.negotiation || has_negotiation_config(entries) || logs_trace2_config(entries, env)
}

pub(super) fn request_keeps_all_branch_config(request: &Request, entries: &[Entry]) -> bool {
    let Ok(at) = global_options(&request.args) else { return true };
    let Ok(fetch) = fetch_options(&request.args[at + 1..]) else { return true };
    keeps_all_branch_config(&fetch, entries, &request.env)
}

/// Whether the fetch can read the current branch's upstream (`branch.<name>.remote` and
/// `branch.<name>.merge`): true unless the command line names both a remote and at least one
/// refspec and no negotiation-tip/restrict/include option or config is active.
#[must_use]
pub fn uses_upstream(fetch: &Fetch<'_>, entries: &[Entry]) -> bool {
    fetch.remotes.is_empty() || fetch.refspecs.is_empty() || fetch.negotiation || has_negotiation_config(entries)
}

/// Whether a command-line refspec names a destination, as `<src>:<dst>` and `tag <name>` do.
#[must_use]
pub fn names_destination(refspec: &OsStr) -> bool {
    let bytes = refspec.as_bytes();
    let bytes = bytes.strip_prefix(b"+").unwrap_or(bytes);
    bytes == b"tag" || bytes.iter().position(|b| *b == b':').is_some_and(|colon| colon + 1 < bytes.len())
}

/// Whether a configured `remote.<name>.fetch` refspec writes only under `refs/remotes/` or
/// `refs/tags/`, or nowhere.
#[must_use]
pub fn configured_destination_ok(refspec: &[u8]) -> bool {
    let refspec = refspec.strip_prefix(b"+").unwrap_or(refspec);
    if refspec.starts_with(b"^") {
        return true;
    }
    match refspec.iter().position(|b| *b == b':') {
        None => true,
        Some(colon) => {
            let dst = &refspec[colon + 1..];
            dst.is_empty() || dst.starts_with(b"refs/remotes/") || dst.starts_with(b"refs/tags/")
        }
    }
}

/// One setting from `git config --list -z`: its name as git prints it, section and key in lower
/// case, and its value, `None` for a key with no `=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// `section.key` or `section.subsection.key`.
    pub name: Vec<u8>,
    /// The value.
    pub value: Option<Vec<u8>>,
}

impl Entry {
    /// The section, the subsection if any, and the key.
    fn parts(&self) -> (&[u8], Option<&[u8]>, &[u8]) {
        let first = self.name.iter().position(|b| *b == b'.').unwrap_or(self.name.len());
        let last = self.name.iter().rposition(|b| *b == b'.').unwrap_or(self.name.len());
        let section = &self.name[..first];
        if first >= last {
            return (section, None, self.name.get(first + 1..).unwrap_or_default());
        }
        (section, Some(&self.name[first + 1..last]), &self.name[last + 1..])
    }
}

/// The settings in `git config --list -z` output, with or without `--show-origin`.
#[must_use]
pub fn entries(list: &[u8], with_origin: bool) -> Vec<Entry> {
    let mut fields = list.split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(field) = fields.next() {
        let field = if with_origin { fields.next().unwrap_or_default() } else { field };
        if field.is_empty() {
            continue;
        }
        let entry = match field.iter().position(|b| *b == b'\n') {
            Some(nl) => Entry { name: field[..nl].to_vec(), value: Some(field[nl + 1..].to_vec()) },
            None => Entry { name: field.to_vec(), value: None },
        };
        out.push(entry);
    }
    out
}

/// The last value of `name`.
fn last<'a>(entries: &'a [Entry], name: &[u8]) -> Option<&'a Entry> {
    entries.iter().rev().find(|entry| entry.name == name)
}

/// Git's boolean: `None` for a key with no `=`, which is true.
fn maybe_bool(value: Option<&[u8]>) -> Option<bool> {
    let Some(value) = value else { return Some(true) };
    if value.is_empty() {
        return Some(false);
    }
    let text = String::from_utf8_lossy(value).to_ascii_lowercase();
    match text.as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" => Some(false),
        number => number.parse::<i64>().ok().map(|n| n != 0),
    }
}

/// Whether the fetch cannot recurse into a submodule by its settings: the command line's choice,
/// else what git reads from `fetch.recurseSubmodules` and `submodule.recurse`. Git takes the last of
/// the two keys, and ADR 0037 reads `fetch.recurseSubmodules` first, so both readings must say off.
#[must_use]
pub fn recursion_off(cli: Option<bool>, entries: &[Entry]) -> bool {
    if let Some(on) = cli {
        return !on;
    }
    let off = |entry: &Entry| match entry.name.as_slice() {
        b"fetch.recursesubmodules" => {
            entry.value.as_deref() != Some(b"on-demand") && maybe_bool(entry.value.as_deref()) == Some(false)
        }
        _ => maybe_bool(entry.value.as_deref()) == Some(false),
    };
    let ordered = last(entries, b"fetch.recursesubmodules").or_else(|| last(entries, b"submodule.recurse"));
    let latest = entries
        .iter()
        .rev()
        .find(|entry| matches!(entry.name.as_slice(), b"fetch.recursesubmodules" | b"submodule.recurse"));
    ordered.is_some_and(off) && latest.is_some_and(off)
}

/// Whether `url`, as `git ls-remote --get-url` prints it, uses one of git's own transports at an
/// address that does not depend on the working directory.
#[must_use]
pub fn own_transport(url: &[u8]) -> bool {
    if url.windows(2).any(|pair| pair == b"::") {
        return false;
    }
    for scheme in [b"https://".as_slice(), b"http://", b"ssh://", b"git://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            return !rest.is_empty();
        }
    }
    if let Some(rest) = url.strip_prefix(b"file://") {
        return rest.starts_with(b"/");
    }
    if url.starts_with(b"/") {
        return true;
    }
    if url.windows(3).any(|w| w == b"://") {
        return false;
    }
    url.iter().position(|b| *b == b':').is_some_and(|colon| colon > 0 && !url[..colon].contains(&b'/'))
}

/// The remotes a request could fetch that need their URL checked, as names `git ls-remote
/// --get-url` takes: every configured remote, every group member that is not one, and every name
/// on the command line that is neither.
#[must_use]
pub fn remotes_to_check(entries: &[Entry], named: &[&OsStr]) -> BTreeSet<Vec<u8>> {
    let configured: BTreeSet<Vec<u8>> = entries
        .iter()
        .filter_map(|entry| match entry.parts() {
            (b"remote", Some(name), _) => Some(name.to_vec()),
            _ => None,
        })
        .collect();
    let mut out = configured.clone();
    for name in named {
        let name = name.as_bytes();
        if configured.contains(name) {
            continue;
        }
        let group: Vec<u8> = [b"remotes.".as_slice(), name].concat();
        let members: Vec<&Entry> = entries.iter().filter(|entry| entry.name == group).collect();
        if members.is_empty() {
            out.insert(name.to_vec());
        }
        for member in members.iter().filter_map(|entry| entry.value.as_deref()) {
            for word in member.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()) {
                out.insert(word.to_vec());
            }
        }
    }
    out
}

/// Whether the config names a remote helper, an upload-pack or a proxy command.
#[must_use]
pub fn starts_transport_programs(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| {
        entry.name == b"core.gitproxy" || matches!(entry.parts(), (b"remote", Some(_), b"vcs" | b"uploadpack"))
    })
}

/// The hooks a fetch can start.
pub const FETCH_HOOKS: &[&str] = &["reference-transaction", "pre-auto-gc"];

/// Whether the config sets a hook for an event a fetch can start.
#[must_use]
pub fn configures_fetch_hook(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| {
        matches!(entry.parts(), (b"hook", Some(_), b"event"))
            && entry.value.as_deref().is_some_and(|event| {
                FETCH_HOOKS.iter().any(|hook| hook.as_bytes().eq_ignore_ascii_case(event.trim_ascii()))
            })
    })
}

/// How drawbard checks a setting's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// One path, which must start with `/`.
    Path,
    /// A `:`-separated list of paths, each of which must start with `/`.
    PathList,
    /// A command line, checked word by word.
    Command,
    /// A `GIT_TRACE*` target: a path, or a number or a boolean.
    Trace,
    /// `http.pinnedPubkey`: `sha256//` hashes, or a path.
    PinnedPubkey,
    /// `KRB5CCNAME`: a path, alone or after `FILE:` or `DIR:`, or a cache with no file.
    CredentialCache,
    /// Names no file.
    Value,
}

use Class::{Command, CredentialCache, Path as P, PathList, PinnedPubkey, Trace, Value as V};

const CORE: &[(&str, Class)] = &[
    ("abbrev", V),
    ("alternaterefscommand", Command),
    ("alternaterefsprefixes", V),
    ("askpass", P),
    ("attributesfile", P),
    ("autocrlf", V),
    ("bare", V),
    ("bigfilethreshold", V),
    ("checkroundtripencoding", V),
    ("checkstat", V),
    ("commentchar", V),
    ("commentstring", V),
    ("commitgraph", V),
    ("compression", V),
    ("configlocktimeout", V),
    ("createobject", V),
    ("deltabasecachelimit", V),
    ("editor", V),
    ("eol", V),
    ("excludesfile", P),
    ("filemode", V),
    ("filesreflocktimeout", V),
    ("fsmonitor", V),
    ("fsmonitorhookversion", V),
    ("fsync", V),
    ("fsyncmethod", V),
    ("fsyncobjectfiles", V),
    ("gitproxy", Command),
    ("hidedotfiles", V),
    ("hookspath", P),
    ("ignorecase", V),
    ("ignorestat", V),
    ("lockfilepid", V),
    ("logallrefupdates", V),
    ("loosecompression", V),
    ("maxtreedepth", V),
    ("multipackindex", V),
    ("notesref", V),
    ("packedgitlimit", V),
    ("packedgitwindowsize", V),
    ("packedrefstimeout", V),
    ("pager", V),
    ("precomposeunicode", V),
    ("prefersymlinkrefs", V),
    ("preloadindex", V),
    ("protecthfs", V),
    ("protectntfs", V),
    ("quotepath", V),
    ("repositoryformatversion", V),
    ("safecrlf", V),
    ("sharedrepository", V),
    ("sparsecheckout", V),
    ("sparsecheckoutcone", V),
    ("splitindex", V),
    ("sshcommand", Command),
    ("symlinks", V),
    ("trustctime", V),
    ("unsetenvvars", V),
    ("untrackedcache", V),
    ("usereplacerefs", V),
    ("warnambiguousrefs", V),
    ("whitespace", V),
    ("worktree", P),
];

const CREDENTIAL: &[(&str, Class)] = &[
    ("helper", Command),
    ("interactive", V),
    ("protectprotocol", V),
    ("sanitizeprompt", V),
    ("usehttppath", V),
    ("username", V),
];

const HTTP: &[(&str, Class)] = &[
    ("cookiefile", P),
    ("curloptresolve", V),
    ("delegation", V),
    ("emptyauth", V),
    ("extraheader", V),
    ("followredirects", V),
    ("keepalivecount", V),
    ("keepaliveidle", V),
    ("keepaliveinterval", V),
    ("lowspeedlimit", V),
    ("lowspeedtime", V),
    ("maxrequests", V),
    ("maxretries", V),
    ("maxretrytime", V),
    ("minsessions", V),
    ("noepsv", V),
    ("pinnedpubkey", PinnedPubkey),
    ("postbuffer", V),
    ("proactiveauth", V),
    ("proxy", V),
    ("proxyauthmethod", V),
    ("proxysslcainfo", P),
    ("proxysslcert", P),
    ("proxysslcertpasswordprotected", V),
    ("proxysslkey", P),
    ("retryafter", V),
    ("savecookies", V),
    ("schannelcheckrevoke", V),
    ("schannelusesslcainfo", V),
    ("sslbackend", V),
    ("sslcainfo", P),
    ("sslcapath", P),
    ("sslcert", P),
    ("sslcertpasswordprotected", V),
    ("sslcerttype", V),
    ("sslcipherlist", V),
    ("sslkey", P),
    ("sslkeytype", V),
    ("ssltry", V),
    ("sslverify", V),
    ("sslversion", V),
    ("useragent", V),
    ("version", V),
];

const FETCH: &[(&str, Class)] = &[
    ("all", V),
    ("bundlecreationtoken", V),
    ("bundleuri", P),
    ("followremotehead", V),
    ("fsckobjects", V),
    ("negotiationalgorithm", V),
    ("output", V),
    ("parallel", V),
    ("prune", V),
    ("prunetags", V),
    ("recursesubmodules", V),
    ("showforcedupdates", V),
    ("unpacklimit", V),
    ("writecommitgraph", V),
];

const FSCK_MESSAGES: &[&str] = &[
    "baddate",
    "baddateoverflow",
    "bademail",
    "badfilemode",
    "badgpgsig",
    "badheadtarget",
    "badheadercontinuation",
    "badname",
    "badobjectsha1",
    "badpackedrefentry",
    "badpackedrefheader",
    "badparentsha1",
    "badrefcontent",
    "badreffiletype",
    "badrefname",
    "badrefoid",
    "badreferentname",
    "badreftabletablename",
    "badtagname",
    "badtimezone",
    "badtree",
    "badtreesha1",
    "badtype",
    "duplicateentries",
    "emptyname",
    "emptypackedrefsfile",
    "extraheaderentry",
    "fullpathname",
    "gitattributesblob",
    "gitattributeslarge",
    "gitattributeslinelength",
    "gitattributesmissing",
    "gitattributessymlink",
    "gitignoresymlink",
    "gitmodulesblob",
    "gitmoduleslarge",
    "gitmodulesmissing",
    "gitmodulesname",
    "gitmodulesparse",
    "gitmodulespath",
    "gitmodulessymlink",
    "gitmodulesupdate",
    "gitmodulesurl",
    "hasdot",
    "hasdotdot",
    "hasdotgit",
    "largepathname",
    "mailmapsymlink",
    "missingauthor",
    "missingcommitter",
    "missingemail",
    "missingnamebeforeemail",
    "missingobject",
    "missingspacebeforedate",
    "missingspacebeforeemail",
    "missingtag",
    "missingtagentry",
    "missingtaggerentry",
    "missingtree",
    "missingtype",
    "missingtypeentry",
    "multipleauthors",
    "nulincommit",
    "nulinheader",
    "nullsha1",
    "packedrefentrynotterminated",
    "packedrefunsorted",
    "refmissingnewline",
    "symlinkref",
    "symreftargetisnotaref",
    "trailingrefcontent",
    "treenotsorted",
];

const FSCK_MORE: &[&str] = &["unknowntype", "unterminatedheader", "zeropaddeddate", "zeropaddedfilemode"];

const GC: &[(&str, Class)] = &[
    ("aggressivedepth", V),
    ("aggressivewindow", V),
    ("auto", V),
    ("autodetach", V),
    ("autopacklimit", V),
    ("bigpackthreshold", V),
    ("cruftpacks", V),
    ("logexpiry", V),
    ("maxcruftsize", V),
    ("packrefs", V),
    ("pruneexpire", V),
    ("recentobjectshook", Command),
    ("reflogexpire", V),
    ("reflogexpireunreachable", V),
    ("repackfilter", V),
    ("repackfilterto", P),
    ("rerereresolved", V),
    ("rerereunresolved", V),
    ("worktreepruneexpire", V),
    ("writecommitgraph", V),
];

const MAINTENANCE: &[(&str, Class)] = &[("auto", V), ("autodetach", V), ("strategy", V), ("repo", P)];
const MAINTENANCE_TASK: &[&str] = &["enabled", "schedule", "auto", "splitfactor", "batchsize"];

const REMOTE: &[(&str, Class)] = &[
    ("advertisedas", V),
    ("fetch", V),
    ("followremotehead", V),
    ("mirror", V),
    ("negotiationinclude", V),
    ("negotiationrestrict", V),
    ("partialclonefilter", V),
    ("promisor", V),
    ("proxy", V),
    ("proxyauthmethod", V),
    ("prune", V),
    ("prunetags", V),
    ("push", V),
    ("pushurl", V),
    ("receivepack", V),
    ("serveroption", V),
    ("skipdefaultupdate", V),
    ("skipfetchall", V),
    ("tagopt", V),
    ("uploadpack", Command),
    ("url", V),
];

const SUBMODULE: &[&str] =
    &["active", "alternateerrorstrategy", "alternatelocation", "fetchjobs", "propagatebranches", "recurse"];
const SUBMODULE_NAMED: &[&str] = &["active", "branch", "fetchrecursesubmodules", "gitdir", "ignore", "update", "url"];
const TRANSFER: &[&str] =
    &["advertiseobjectinfo", "advertisesid", "bundleuri", "credentialsinurl", "fsckobjects", "hiderefs", "unpacklimit"];
const HOOK_NAMED: &[&str] = &["command", "enabled", "event", "jobs", "parallel"];

fn find(table: &[(&str, Class)], key: &[u8]) -> Option<Class> {
    table.iter().find(|(name, _)| name.as_bytes() == key).map(|(_, class)| *class)
}

fn known(list: &[&str], key: &[u8]) -> Option<Class> {
    list.iter().any(|name| name.as_bytes() == key).then_some(V)
}

/// The class of a config setting in one of the sections a fetch reads, `None` for one drawbard does
/// not know, or `Some(Value)` for a setting in any other section, which the rule does not check.
#[must_use]
pub fn config_class(entry: &Entry) -> Option<Class> {
    let (section, sub, key) = entry.parts();
    match (section, sub) {
        (b"core", None) => find(CORE, key),
        (b"credential", _) => find(CREDENTIAL, key),
        (b"http", _) => find(HTTP, key),
        (b"remote", Some(_)) => find(REMOTE, key),
        (b"remote", None) => (key == b"pushdefault").then_some(V),
        (b"url", Some(_)) => matches!(key, b"insteadof" | b"pushinsteadof").then_some(V),
        (b"fetch", None) => find(FETCH, key),
        (b"fetch", Some(b"fsck")) if key == b"skiplist" => Some(P),
        (b"fetch", Some(b"fsck")) => known(FSCK_MESSAGES, key).or_else(|| known(FSCK_MORE, key)),
        (b"fsck", None) if key == b"skiplist" => Some(P),
        (b"fsck", None) => known(FSCK_MESSAGES, key).or_else(|| known(FSCK_MORE, key)),
        (b"transfer", None) => known(TRANSFER, key),
        (b"protocol", None) => matches!(key, b"allow" | b"version").then_some(V),
        (b"protocol", Some(_)) => (key == b"allow").then_some(V),
        (b"ssh", None) => (key == b"variant").then_some(V),
        (b"submodule", None) => known(SUBMODULE, key),
        (b"submodule", Some(_)) => known(SUBMODULE_NAMED, key),
        (b"gc", None) => find(GC, key),
        (b"gc", Some(_)) => matches!(key, b"reflogexpire" | b"reflogexpireunreachable").then_some(V),
        (b"maintenance", None) => find(MAINTENANCE, key),
        (b"maintenance", Some(_)) => known(MAINTENANCE_TASK, key),
        (b"hook", None) => (key == b"jobs").then_some(V),
        (b"hook", Some(_)) => known(HOOK_NAMED, key),
        (b"core" | b"fetch" | b"fsck" | b"transfer" | b"ssh" | b"url", _) => None,
        _ => Some(V),
    }
}

const GIT_ENV: &[(&str, Class)] = &[
    ("GIT_DIR", P),
    ("GIT_WORK_TREE", P),
    ("GIT_COMMON_DIR", P),
    ("GIT_INDEX_FILE", P),
    ("GIT_INDEX_VERSION", V),
    ("GIT_OBJECT_DIRECTORY", P),
    ("GIT_ALTERNATE_OBJECT_DIRECTORIES", PathList),
    ("GIT_CEILING_DIRECTORIES", PathList),
    ("GIT_DISCOVERY_ACROSS_FILESYSTEM", V),
    ("GIT_NAMESPACE", V),
    ("GIT_DEFAULT_HASH", V),
    ("GIT_DEFAULT_REF_FORMAT", V),
    ("GIT_CONFIG", P),
    ("GIT_CONFIG_GLOBAL", P),
    ("GIT_CONFIG_SYSTEM", P),
    ("GIT_CONFIG_NOSYSTEM", V),
    ("GIT_CONFIG_COUNT", V),
    ("GIT_CONFIG_PARAMETERS", V),
    ("GIT_EXEC_PATH", P),
    ("GIT_TEMPLATE_DIR", P),
    ("GIT_AUTHOR_NAME", V),
    ("GIT_AUTHOR_EMAIL", V),
    ("GIT_AUTHOR_DATE", V),
    ("GIT_COMMITTER_NAME", V),
    ("GIT_COMMITTER_EMAIL", V),
    ("GIT_COMMITTER_DATE", V),
    ("GIT_EDITOR", V),
    ("GIT_SEQUENCE_EDITOR", V),
    ("GIT_PAGER", V),
    ("GIT_SSH", P),
    ("GIT_SSH_COMMAND", Command),
    ("GIT_SSH_VARIANT", V),
    ("GIT_ASKPASS", P),
    ("GIT_TERMINAL_PROMPT", V),
    ("GIT_FLUSH", V),
    ("GIT_TRACE", Trace),
    ("GIT_TRACE_PACK_ACCESS", Trace),
    ("GIT_TRACE_PACKET", Trace),
    ("GIT_TRACE_PACKFILE", Trace),
    ("GIT_TRACE_PERFORMANCE", Trace),
    ("GIT_TRACE_SETUP", Trace),
    ("GIT_TRACE_SHALLOW", Trace),
    ("GIT_TRACE_CURL", Trace),
    ("GIT_TRACE_CURL_NO_DATA", Trace),
    ("GIT_TRACE_REFS", Trace),
    ("GIT_TRACE_FSMONITOR", Trace),
    ("GIT_TRACE_REDACT", Trace),
    ("GIT_TRACE2", Trace),
    ("GIT_TRACE2_EVENT", Trace),
    ("GIT_TRACE2_PERF", Trace),
    ("GIT_TRACE2_EVENT_NESTING", Trace),
    ("GIT_TRACE2_PERF_BRIEF", Trace),
    ("GIT_TRACE2_DST_DEBUG", Trace),
    ("GIT_TRACE2_REDACT", Trace),
    ("GIT_TRACE2_CONFIG_PARAMS", V),
    ("GIT_TRACE2_ENV_VARS", V),
    ("GIT_LITERAL_PATHSPECS", V),
    ("GIT_GLOB_PATHSPECS", V),
    ("GIT_NOGLOB_PATHSPECS", V),
    ("GIT_ICASE_PATHSPECS", V),
    ("GIT_REFLOG_ACTION", V),
    ("GIT_REF_PARANOIA", V),
    ("GIT_COMMIT_GRAPH_PARANOIA", V),
    ("GIT_ALLOW_PROTOCOL", V),
    ("GIT_PROTOCOL_FROM_USER", V),
    ("GIT_OPTIONAL_LOCKS", V),
    ("GIT_PRINT_SHA1_ELLIPSIS", V),
    ("GIT_SSL_NO_VERIFY", V),
    ("GIT_SSL_CERT", P),
    ("GIT_SSL_KEY", P),
    ("GIT_SSL_CERT_PASSWORD_PROTECTED", V),
    ("GIT_SSL_CIPHER_LIST", V),
    ("GIT_SSL_VERSION", V),
    ("GIT_SSL_CAINFO", P),
    ("GIT_SSL_CAPATH", P),
    ("GIT_HTTP_LOW_SPEED_LIMIT", V),
    ("GIT_HTTP_LOW_SPEED_TIME", V),
    ("GIT_HTTP_MAX_REQUESTS", V),
    ("GIT_HTTP_USER_AGENT", V),
    ("GIT_HTTP_PROXY_AUTHMETHOD", V),
    ("GIT_CURL_VERBOSE", V),
    ("GIT_CURL_FTP_NO_EPSV", V),
    ("GIT_PROXY_SSL_CERT", P),
    ("GIT_PROXY_SSL_KEY", P),
    ("GIT_PROXY_SSL_CERT_PASSWORD_PROTECTED", V),
    ("GIT_PROXY_SSL_CAINFO", P),
    ("GIT_PROXY_COMMAND", Command),
    ("GIT_SHALLOW_FILE", P),
    ("GIT_PROTOCOL", V),
    ("GIT_NO_REPLACE_OBJECTS", V),
    ("GIT_REPLACE_REF_BASE", V),
    ("GIT_NO_LAZY_FETCH", V),
];

const GIT_ENV_MORE: &[&str] = &[
    "GIT_MERGE_VERBOSITY",
    "GIT_MERGE_AUTOEDIT",
    "GIT_DIFF_OPTS",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_PATH_COUNTER",
    "GIT_DIFF_PATH_TOTAL",
    "GIT_ADVICE",
    "GIT_ATTR_NOSYSTEM",
    "GIT_PROGRESS_DELAY",
];

const OTHER_ENV: &[(&str, Class)] = &[
    ("PATH", PathList),
    ("HOME", P),
    ("XDG_CONFIG_HOME", P),
    ("CURL_CA_BUNDLE", P),
    ("SSL_CERT_FILE", P),
    ("SSL_CERT_DIR", P),
    ("SSH_ASKPASS", P),
    ("SSH_AUTH_SOCK", P),
    ("KRB5CCNAME", CredentialCache),
];

/// The class of an environment variable: every `GIT_*` one drawbard knows, `None` for one it does
/// not, and the few others that name files. Every other variable is `Some(Value)`.
#[must_use]
pub fn env_class(name: &[u8]) -> Option<Class> {
    if let Some(class) = GIT_ENV.iter().chain(OTHER_ENV).find(|(n, _)| n.as_bytes() == name).map(|(_, c)| *c) {
        return Some(class);
    }
    if GIT_ENV_MORE.iter().any(|n| n.as_bytes() == name) {
        return Some(V);
    }
    for prefix in [b"GIT_CONFIG_KEY_".as_slice(), b"GIT_CONFIG_VALUE_"] {
        if name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit)) {
            return Some(V);
        }
    }
    if name.starts_with(b"GIT_") { None } else { Some(V) }
}

fn absolute(value: &[u8]) -> bool {
    value.starts_with(b"/")
}

fn all_digits(value: &[u8]) -> bool {
    !value.is_empty() && value.iter().all(u8::is_ascii_digit)
}

/// Whether `word` is a name a shell finds on `PATH` or passes on: no `/`, and no leading `.`.
fn bare_name(word: &[u8]) -> bool {
    !word.is_empty() && !word.contains(&b'/') && !word.starts_with(b".")
}

/// Whether a command line names no file relative to the worktree, by ADR 0037's word rules.
#[must_use]
pub fn command_ok(value: &[u8]) -> bool {
    let mut words = value.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()).peekable();
    let Some(first) = words.next() else { return true };
    let shell_abs = first.strip_prefix(b"!").is_some_and(absolute);
    if !(absolute(first) || first.starts_with(b"~") || bare_name(first) || shell_abs) {
        return false;
    }
    while let Some(word) = words.next_if(|word| !word.starts_with(b"-")) {
        if !bare_name(word) {
            return false;
        }
    }
    words.all(|word| {
        if let Some(long) = word.strip_prefix(b"--") {
            return match long.iter().position(|b| *b == b'=') {
                None => option_name(long),
                Some(eq) => option_name(&long[..eq]) && (absolute(&long[eq + 1..]) || all_digits(&long[eq + 1..])),
            };
        }
        if let Some(short) = word.strip_prefix(b"-") {
            return matches!(short, [letter] if letter.is_ascii_alphanumeric());
        }
        absolute(word) || word.starts_with(b"~") || all_digits(word)
    })
}

fn option_name(name: &[u8]) -> bool {
    !name.is_empty() && name.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Whether `value` passes its class's rule. A key with no `=` passes only as a [`Class::Value`].
#[must_use]
pub fn passes(class: Class, value: Option<&[u8]>) -> bool {
    let Some(value) = value else { return class == V };
    match class {
        V => true,
        P => absolute(value),
        PathList => value.split(|b| *b == b':').all(absolute),
        Command => command_ok(value),
        Trace => absolute(value) || all_digits(value) || maybe_bool(Some(value)).is_some(),
        PinnedPubkey => {
            value.split(|b| *b == b';').all(|hash| hash.trim_ascii().starts_with(b"sha256//")) || absolute(value)
        }
        CredentialCache => match [b"FILE:".as_slice(), b"DIR:"].iter().find_map(|kind| value.strip_prefix(*kind)) {
            Some(path) => absolute(path),
            None => {
                absolute(value)
                    || [b"KEYRING:".as_slice(), b"KCM:", b"MEMORY:", b"API:"].iter().any(|kind| value.starts_with(kind))
            }
        },
    }
}

/// Checks every config setting and environment variable against the table: one drawbard does not
/// know fails with [`Narrow::Unclassified`], and then one whose value could name a file relative to
/// the worktree with [`Narrow::RelativePath`].
///
/// # Errors
///
/// The first of those two rules that a setting or variable fails.
pub fn classify(entries: &[Entry], env: &[(OsString, OsString)]) -> Result<(), Narrow> {
    let config = entries.iter().map(|entry| (config_class(entry), entry.value.as_deref()));
    let vars = env.iter().map(|(name, value)| (env_class(name.as_bytes()), Some(value.as_bytes())));
    let all: Vec<_> = config.chain(vars).collect();
    if all.iter().any(|(class, _)| class.is_none()) {
        return Err(Narrow::Unclassified);
    }
    if all.iter().any(|(class, value)| class.is_some_and(|class| !passes(class, *value))) {
        return Err(Narrow::RelativePath);
    }
    Ok(())
}

/// The upstream of the current branch: every value of `branch.<name>.remote` and of
/// `branch.<name>.merge` for the branch `head` names, empty for a detached `HEAD` or a branch with
/// neither.
pub type Upstream = (Vec<Vec<u8>>, Vec<Vec<u8>>);

/// Documented git 2.56 `branch.<name>.*` keys: `remote` and `merge` live in [`RepoKey::upstream`]
/// when the fetch can read them, and `git fetch` ignores the rest (except valueless string keys).
const BRANCH_KNOWN: &[&str] =
    &["remote", "merge", "pushremote", "mergeoptions", "rebase", "description", "deletemerged"];

/// `branch.<name>.*` keys that git's `remote.c:handle_config` rejects with exit 128 when written
/// without a value (`value` is `None`).
const BRANCH_STRING_KEYS: &[&str] = &["remote", "merge", "pushremote"];

/// The branch `head`, the output of `git symbolic-ref -q HEAD`, names, or `None` for a detached
/// `HEAD` or a ref outside `refs/heads/`.
fn current_branch(head: Option<&[u8]>) -> Option<&[u8]> {
    head.map(|head| head.strip_suffix(b"\n").unwrap_or(head)).and_then(|head| head.strip_prefix(b"refs/heads/"))
}

/// The upstream of `head`, the output of `git symbolic-ref -q HEAD`, as `entries` set it.
#[must_use]
pub fn upstream(entries: &[Entry], head: Option<&[u8]>) -> Upstream {
    let Some(branch) = current_branch(head) else {
        return (Vec::new(), Vec::new());
    };
    let values = |key: &[u8]| -> Vec<Vec<u8>> {
        let name = [b"branch.".as_slice(), branch, b".", key].concat();
        entries.iter().filter(|entry| entry.name == name).map(|entry| entry.value.clone().unwrap_or_default()).collect()
    };
    (values(b"remote"), values(b"merge"))
}

/// A digest of the settings that can affect `git fetch`, names and values in order, without the
/// files they came from.
///
/// `branch.<name>.*` entries with a non-empty `<name>` (other than valueless `remote`, `merge`, or
/// `pushremote`, which git's remote config parser rejects) are omitted for branches other than
/// `head`'s current branch because `git fetch` reads none of them. Documented git 2.56
/// `branch.<current>.*` entries (except those same valueless string keys) are omitted because
/// `remote` and `merge` live in [`RepoKey::upstream`] when used and `git fetch` ignores the rest.
/// Any unknown `branch.<current>.<key>` is hashed without the branch name in a separate ordered
/// tail after the retained entries so its position in the config file relative to other settings
/// does not split equivalent branches. Malformed `branch.<name>.*` entries (empty `<name>`, or
/// valueless `remote`, `merge`, or `pushremote`) are kept verbatim because git's remote config
/// parser rejects them.
/// When `keep_branch_config` is true (negotiation tips/restrict/include or Trace2 config-param
/// logging is active), every entry is hashed verbatim so branch-dependent revision resolution and
/// Trace2 output remain part of the key.
#[must_use]
pub fn config_digest(entries: &[Entry], head: Option<&[u8]>, keep_branch_config: bool) -> [u8; 32] {
    let branch = current_branch(head);
    let mut digest = Sha256::new();
    let mut current_unknown = Vec::new();
    let hash_entry = |digest: &mut Sha256, tag: u8, name: &[u8], value: Option<&[u8]>| {
        digest.update([tag]);
        digest.update((name.len() as u64).to_be_bytes());
        digest.update(name);
        match value {
            None => digest.update([0]),
            Some(value) => {
                digest.update([1]);
                digest.update((value.len() as u64).to_be_bytes());
                digest.update(value);
            }
        }
    };
    for entry in entries {
        if keep_branch_config {
            hash_entry(&mut digest, 0, &entry.name, entry.value.as_deref());
            continue;
        }
        match entry.parts() {
            (b"branch", Some(sub), key)
                if !sub.is_empty()
                    && (entry.value.is_some() || !BRANCH_STRING_KEYS.iter().any(|k| k.as_bytes() == key)) =>
            {
                if Some(sub) == branch && !BRANCH_KNOWN.iter().any(|known| known.as_bytes() == key) {
                    current_unknown.push((key, entry.value.as_deref()));
                }
            }
            _ => hash_entry(&mut digest, 0, &entry.name, entry.value.as_deref()),
        }
    }
    for (key, value) in current_unknown {
        hash_entry(&mut digest, 1, key, value);
    }
    digest.finalize().into()
}

/// A request's repository key, ADR 0037's and ADR 0039's equivalence key: two requests share a
/// fetch under it only when they would start the same git with the same arguments, umask, lease
/// wait and environment, in the same repository, with the same narrowed config digest and, unless
/// the command line names both a remote and refspecs, the same upstream.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoKey {
    pub(super) git: PathBuf,
    pub(super) args: Vec<OsString>,
    pub(super) env: Vec<(OsString, OsString)>,
    pub(super) umask: u32,
    pub(super) wait_secs: Option<u64>,
    pub(super) repo: (u64, u64),
    pub(super) config: [u8; 32],
    pub(super) upstream: Option<Upstream>,
}

/// What [`eligible`] learns of a request it seats under the repository key.
#[derive(Debug, Clone)]
pub struct Eligible {
    /// The key.
    pub key: RepoKey,
    /// The caller's own `FETCH_HEAD`, to tell whether it is the first caller's.
    pub fetch_head: PathBuf,
    recurse: bool,
    includes: bool,
    keep_branch_config: bool,
}

fn read_config(request: &Request, args: &[&str]) -> Result<Vec<u8>, String> {
    let as_fetch_reads_it = Request {
        env: request.env.iter().filter(|(name, _)| name != "GIT_CONFIG").cloned().collect(),
        ..request.clone()
    };
    let config = query(&as_fetch_reads_it, args)?;
    if !config.status.success() || config.stdout.len() > super::MAX_OUTPUT {
        return Err("git cannot read the config".to_owned());
    }
    Ok(config.stdout)
}

fn include_paths(request: &Request) -> Option<BTreeSet<PathBuf>> {
    let args = ["config", "--show-origin", "-z", "--type=path", "--get-regexp", r"^include(if\..*)?\.path$"];
    let out = read_config(request, &args).ok()?;
    let mut paths = BTreeSet::new();
    let mut top = None;
    let mut fields = out.strip_suffix(&[0])?.split(|b| *b == 0);
    while let Some(origin) = fields.next() {
        let setting = fields.next()?;
        let value = setting.splitn(2, |b| *b == b'\n').nth(1)?;
        let path = Path::new(OsStr::from_bytes(value));
        if path.is_absolute() {
            paths.insert(path.to_owned());
        } else if origin == b"command line:" && setting.starts_with(b"includeif.") {
            // Git rejects a relative command-line include when the condition matches.
            continue;
        } else {
            let source = Path::new(OsStr::from_bytes(origin.strip_prefix(b"file:")?));
            let mut path = source.parent()?.join(path);
            if path.is_relative() {
                let root = top.get_or_insert_with(|| super::config_root(request));
                path = root.join(path);
            }
            paths.insert(path);
        }
    }
    Some(paths)
}

fn legacy_system_config(request: &Request, paths: &mut BTreeSet<PathBuf>) -> Option<()> {
    // Ask Git about its environment because a wrapper can change it before exec.
    let disabled =
        ["--config-env=drawbar.nosystem=GIT_CONFIG_NOSYSTEM", "config", "--bool", "--get", "drawbar.nosystem"];
    if read_config(request, &disabled).is_ok_and(|value| value == b"true\n") {
        return Some(());
    }
    let list = ["config", "--system", "--no-includes", "--show-origin", "--name-only", "-z", "--list"];
    let origins = read_config(request, &list).unwrap_or_default();
    if let Some(origin) = origins.strip_prefix(b"file:") {
        let file = &origin[..origin.iter().position(|b| *b == 0)?];
        return record_system_path(paths, file);
    }
    let args = ["--config-env=drawbar.system=GIT_CONFIG_SYSTEM", "config", "-z", "--get", "drawbar.system"];
    let explicit = read_config(request, &args).ok()?;
    record_system_path(paths, explicit.strip_suffix(&[0])?)
}

fn record_system_path(paths: &mut BTreeSet<PathBuf>, bytes: &[u8]) -> Option<()> {
    let path = Path::new(OsStr::from_bytes(bytes));
    if !path.is_absolute() || bytes.contains(&0) {
        return None;
    }
    paths.insert(path.to_owned());
    Some(())
}

fn config_locations(request: &Request, paths: &mut BTreeSet<PathBuf>) -> Option<()> {
    let system = query(request, &["var", "GIT_CONFIG_SYSTEM"]).ok()?;
    match system.status.code() {
        Some(0) if system.stdout.len() <= super::MAX_OUTPUT => {
            record_system_path(paths, system.stdout.strip_suffix(b"\n")?)?;
        }
        Some(1) if system.stdout.is_empty() => {}
        Some(129) if system.stdout.is_empty() => legacy_system_config(request, paths)?,
        _ => return None,
    }
    let value = |name| super::lookup(&request.env, name).map(PathBuf::from);
    if let Some(path) = value("GIT_CONFIG_GLOBAL") {
        paths.insert(path);
        return Some(());
    }
    let home = value("HOME");
    if let Some(dir) = value("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config"))) {
        paths.insert(dir.join("git/config"));
    }
    if let Some(home) = home {
        paths.insert(home.join(".gitconfig"));
    }
    Some(())
}

pub(super) fn repository_paths(request: &Request) -> Result<[PathBuf; 4], String> {
    let args = ["rev-parse", "--git-dir", "--git-common-dir", "--git-path", "hooks", "--git-path", "FETCH_HEAD"];
    let out = query(request, &args)?;
    let mut fields = out.stdout.split(|byte| *byte == b'\n');
    let paths: [_; 4] = std::array::from_fn(|_| fields.next().unwrap_or_default());
    if out.status.success()
        && out.stdout.len() <= super::MAX_OUTPUT
        && paths.iter().all(|path| !path.is_empty())
        && fields.eq([b"".as_slice()])
    {
        let start = super::start_dir(request);
        return Ok(paths.map(|path| start.join(OsStr::from_bytes(path))));
    }
    Ok([
        path_query(request, &["rev-parse", "--git-dir"])?,
        path_query(request, super::COMMON_DIR)?,
        path_query(request, &["rev-parse", "--git-path", "hooks"])?,
        path_query(request, &["rev-parse", "--git-path", "FETCH_HEAD"])?,
    ])
}

/// Runs ADR 0037's rules on `request`, which runs in the caller's pinned directory with the
/// environment [`repo_env`] gives it, and returns its repository key when it passes them all.
///
/// # Errors
///
/// The first rule it fails, or [`Narrow::Unread`] when a git query a rule needs fails.
pub fn eligible(request: &Request) -> Result<Eligible, Narrow> {
    let at = global_options(&request.args)?;
    let fetch = fetch_options(&request.args[at + 1..])?;
    if fetch.refspecs.iter().any(|refspec| names_destination(refspec)) {
        return Err(Narrow::RefspecDestination);
    }
    let unread = |_| Narrow::Unread;
    let entries = entries(&read_config(request, &["config", "--list", "-z"]).map_err(unread)?, false);
    let head = super::read_head(request).map_err(unread)?;
    let tracked_upstream = upstream(&entries, head.as_deref());
    let configured = entries.iter().filter(|entry| matches!(entry.parts(), (b"remote", Some(_), b"fetch")));
    if configured.filter_map(|entry| entry.value.as_deref()).any(|refspec| !configured_destination_ok(refspec)) {
        return Err(Narrow::RefspecDestination);
    }
    let recurse = !recursion_off(fetch.recurse, &entries);
    let (common, fetch_head) = check_paths(repository_paths(request).map_err(unread)?, recurse)?;
    if recurse && (entries.iter().any(|entry| entry.name.starts_with(b"submodule.")) || has_gitlinks(request)?) {
        return Err(Narrow::Submodules);
    }
    let proxy = request.env.iter().any(|(name, _)| name == "GIT_PROXY_COMMAND");
    if proxy || starts_transport_programs(&entries) {
        return Err(Narrow::Transport);
    }
    let tracked: Vec<&OsStr> = tracked_upstream.0.iter().map(|remote| OsStr::from_bytes(remote)).collect();
    let named = if fetch.remotes.is_empty() { &tracked } else { &fetch.remotes };
    for remote in remotes_to_check(&entries, named) {
        let words = [OsStr::new("ls-remote"), OsStr::new("--get-url"), OsStr::from_bytes(&remote)];
        let out = super::query_os(request, &words).map_err(unread)?;
        let url = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
        if !out.status.success() || !own_transport(url) {
            return Err(Narrow::Transport);
        }
    }
    if configures_fetch_hook(&entries) {
        return Err(Narrow::Hook);
    }
    classify(&entries, &request.env)?;
    let keep_branch_config = keeps_all_branch_config(&fetch, &entries, &request.env);
    let key = RepoKey {
        git: request.git.clone(),
        args: request.args.clone(),
        env: request.env.clone(),
        umask: request.umask,
        wait_secs: request.wait_secs,
        repo: common.id,
        config: config_digest(&entries, head.as_deref(), keep_branch_config),
        upstream: uses_upstream(&fetch, &entries).then_some(tracked_upstream),
    };
    let includes =
        entries.iter().any(|e| matches!(e.parts(), (b"include", None, b"path") | (b"includeif", Some(_), b"path")));
    Ok(Eligible { key, fetch_head, recurse, includes, keep_branch_config })
}

impl Eligible {
    pub(super) fn index_matches(&self, request: &Request) -> bool {
        !self.recurse || has_gitlinks(request) == Ok(false)
    }

    pub(super) fn adoption_inputs(&self, request: &Request, common: &Path) -> Option<AdoptionInputs> {
        let git_dir = self.fetch_head.parent()?;
        let mut paths = BTreeSet::new();
        config_locations(request, &mut paths)?;
        let marker = discovery_marker(request, git_dir, &mut paths)?;
        let common_file = git_dir.join("commondir");
        paths.extend([
            common_file.clone(),
            git_dir.join("HEAD"),
            git_dir.join("config.worktree"),
            common.join("config"),
            git_dir.join("reftable/tables.list"),
            common.join("reftable/tables.list"),
        ]);
        let mut files: Vec<_> = paths
            .into_iter()
            .map(|path| {
                let stamp = super::stamp(&path);
                (path, stamp)
            })
            .collect();
        if self.includes {
            for path in include_paths(request)? {
                let stamp = super::stamp(&path);
                files.push((path, stamp));
            }
        }
        let git_target = if marker.is_dir() { marker } else { pointer_target(&marker, b"gitdir: ")? };
        let common_target = match super::lookup(&request.env, "GIT_COMMON_DIR") {
            Some(dir) => PathBuf::from(dir),
            None if may_exist(&common_file) => pointer_target(&common_file, b"")?,
            None => git_dir.to_owned(),
        };
        let mut inputs = AdoptionInputs { files, git_target, common_target };
        inputs.track_head(request, common)?;
        Some(inputs)
    }

    pub(super) fn confirm_config(&self, request: &Request, inputs: &mut AdoptionInputs) -> Option<()> {
        let config = read_config(request, &["config", "--list", "-z", "--show-origin"]).ok()?;
        for path in super::config_files(request, &config) {
            let stamp = super::stamp(&path)?;
            inputs.files.push((path, Some(stamp)));
        }
        let entries = entries(&config, true);
        let head = super::read_head(request).ok()?;
        let keep_branch_config = request_keeps_all_branch_config(request, &entries);
        if keep_branch_config != self.keep_branch_config
            || config_digest(&entries, head.as_deref(), keep_branch_config) != self.key.config
            || self.key.upstream.as_ref().is_some_and(|expected| upstream(&entries, head.as_deref()) != *expected)
        {
            return None;
        }
        Some(())
    }

    pub(super) fn live_repository(&self, paths: [PathBuf; 4], inputs: &AdoptionInputs) -> Option<super::Pinned> {
        let (common, fetch_head) = check_paths(paths, self.recurse).ok()?;
        let shared = fs::metadata(&inputs.common_target).ok()?;
        (common.id == self.key.repo
            && fetch_head == self.fetch_head
            && (shared.dev(), shared.ino()) == common.id
            && inputs.git_target.canonicalize().ok()? == self.fetch_head.parent()?
            && inputs.unchanged())
        .then_some(common)
    }
}

fn discovery_marker(request: &Request, git_dir: &Path, paths: &mut BTreeSet<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = super::lookup(&request.env, "GIT_DIR") {
        let path = PathBuf::from(dir);
        paths.insert(path.clone());
        return Some(path);
    }
    for directory in super::real_path(super::start_dir(request)).ok()?.ancestors() {
        let marker = directory.join(".git");
        paths.insert(marker.clone());
        if may_exist(&marker) {
            if !marker.is_dir() || marker.canonicalize().ok()? == git_dir {
                return Some(marker);
            }
            if may_hold_files(&marker) {
                return None;
            }
        }
        if directory == git_dir {
            return Some(directory.to_owned());
        }
    }
    None
}

fn pointer_target(file: &Path, prefix: &[u8]) -> Option<PathBuf> {
    let bytes = crate::worktree::read_pointer(file).ok()??;
    let target = bytes.strip_prefix(prefix)?;
    let end = target.iter().rposition(|b| !matches!(b, b'\r' | b'\n'))?;
    Some(file.parent()?.join(OsStr::from_bytes(&target[..=end])))
}

pub(super) struct AdoptionInputs {
    files: Vec<(PathBuf, Option<super::Stamp>)>,
    git_target: PathBuf,
    common_target: PathBuf,
}

impl AdoptionInputs {
    fn track_head(&mut self, request: &Request, common: &Path) -> Option<()> {
        const MAX_SYMREF_QUERIES: usize = 8;
        let mut name = OsString::from("HEAD");
        for _ in 0..MAX_SYMREF_QUERIES {
            let args = [OsStr::new("symbolic-ref"), OsStr::new("-q"), OsStr::new("--no-recurse"), &name];
            let out = super::query_os(request, &args).ok()?;
            match out.status.code() {
                Some(1) if out.stdout.is_empty() => return Some(()),
                Some(0) if out.stdout.len() <= super::MAX_OUTPUT => {}
                _ => return None,
            }
            let target = out.stdout.strip_suffix(b"\n")?;
            if !target.starts_with(b"refs/heads/") || target.split(|b| *b == b'/').any(|part| part == b"..") {
                return None;
            }
            name = OsStr::from_bytes(target).to_owned();
            let path = common.join(&name);
            if self.files.iter().any(|(known, _)| *known == path) {
                return None;
            }
            let stamp = super::stamp(&path);
            self.files.push((path, stamp));
        }
        None
    }

    fn unchanged(&self) -> bool {
        self.files.iter().all(|(path, stamp)| super::stamp(path) == *stamp)
    }
}

fn check_paths(paths: [PathBuf; 4], recurse: bool) -> Result<(super::Pinned, PathBuf), Narrow> {
    let unread = |_| Narrow::Unread;
    let [git_dir, common, hooks, fetch_head] = paths;
    if recurse && [&git_dir, &common].iter().any(|dir| may_exist(&dir.join("modules"))) {
        return Err(Narrow::Submodules);
    }
    let legacy = ["remotes", "branches"].map(|dir| common.join(dir));
    if legacy.iter().any(|dir| may_hold_files(dir)) {
        return Err(Narrow::Transport);
    }
    let has_hook =
        [hooks, common.join("hooks")].iter().any(|dir| FETCH_HOOKS.iter().any(|hook| may_exist(&dir.join(hook))));
    if has_hook {
        return Err(Narrow::Hook);
    }
    let common = super::pin(&common).map_err(|_| Narrow::Unread)?;
    let fetch_head = super::canonical_fetch_head(&fetch_head).map_err(unread)?;
    Ok((common, fetch_head))
}

/// Whether git could find something at `path`: false only when the daemon sees that nothing is
/// there, so a path it cannot inspect counts as present.
fn may_exist(path: &Path) -> bool {
    !fs::symlink_metadata(path).is_err_and(|err| gone(&err))
}

/// Whether git could open a file in `dir` by name: false only when the daemon lists it empty or
/// sees it is missing, so a directory it cannot list counts as holding files.
fn may_hold_files(dir: &Path) -> bool {
    fs::read_dir(dir).map_or_else(|err| !gone(&err), |mut files| files.next().is_some())
}

/// Whether `err` says the path, or a directory on it, does not exist.
fn gone(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

fn has_gitlinks(request: &Request) -> Result<bool, Narrow> {
    let modes =
        super::query_os(request, &["-c", "core.fsmonitor=", "ls-files", "--format=%(objectmode)"].map(OsStr::new))
            .map_err(|_| Narrow::Unread)?;
    if !modes.status.success() || modes.stdout.len() > super::MAX_OUTPUT {
        return Err(Narrow::Unread);
    }
    Ok(modes.stdout.split(|b| *b == b'\n').any(|mode| mode == b"160000"))
}

#[cfg(test)]
mod tests;
