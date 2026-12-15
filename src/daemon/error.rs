//! Classification and redaction of git's stderr when a fetch `drawbard` runs fails.
//!
//! A failed fetch adds two fields to its event-log record: `error`, a fixed class read from git's
//! full stderr, and `stderr`, the first `fatal:` or `error:` line with URL userinfo removed,
//! token-looking strings replaced by `[redacted]`, and the stored text capped at
//! [`MAX_STDERR_BYTES`] bytes.

/// The most bytes stored in an event-log record's `stderr` field.
pub const MAX_STDERR_BYTES: usize = 200;

const REDACTED: &str = "[redacted]";
const ELLIPSIS: &str = "...";

/// The fixed failure class logged in `error` for a failed fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrorClass {
    /// Authentication, authorization or SSH host/key failure.
    Auth,
    /// Ref or repository lock contention.
    Lock,
    /// Requested remote ref does not exist.
    MissingRef,
    /// Transport, DNS, TLS or server-side network failure.
    Network,
    /// Remote repository or remote name was not found.
    NotFound,
    /// Any other failure, including empty stderr or a signaled git.
    Other,
    /// Network or HTTP timeout.
    Timeout,
}

impl ErrorClass {
    /// Every class, in alphabetical order.
    pub const ALL: [Self; 7] =
        [Self::Auth, Self::Lock, Self::MissingRef, Self::Network, Self::NotFound, Self::Other, Self::Timeout];

    /// The class name written to `events.jsonl` and `drawbar status --json`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Lock => "lock",
            Self::MissingRef => "missing-ref",
            Self::Network => "network",
            Self::NotFound => "not-found",
            Self::Other => "other",
            Self::Timeout => "timeout",
        }
    }

    /// Parses a class name from an event-log record, mapping unknown names to [`Self::Other`].
    #[must_use]
    pub fn from_log_str(name: &str) -> Self {
        match name {
            "auth" => Self::Auth,
            "lock" => Self::Lock,
            "missing-ref" => Self::MissingRef,
            "network" => Self::Network,
            "not-found" => Self::NotFound,
            "timeout" => Self::Timeout,
            _ => Self::Other,
        }
    }
}

/// The classified failure of a fetch git ran, kept on [`super::Outcome`] so joiners, reused
/// answers and fallbacks copy the leader's result without re-scanning stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The fixed error class.
    pub class: ErrorClass,
    /// The first `fatal:` or `error:` line, redacted and capped at [`MAX_STDERR_BYTES`].
    pub stderr: Option<String>,
}

impl Failure {
    /// Classifies `stderr` and extracts its first `fatal:` or `error:` line, redacted and capped.
    #[must_use]
    pub fn from_stderr(stderr: &[u8]) -> Self {
        let text = String::from_utf8_lossy(stderr);
        let class = classify(&text);
        let line = extract_line(&text).map(|line| cap(&redact(&line), MAX_STDERR_BYTES));
        Self { class, stderr: line }
    }
}

/// Classifies a failed fetch's full stderr into one of the fixed [`ErrorClass`] values.
///
/// The full stderr is inspected because SSH and HTTP helpers often print the cause (`Permission
/// denied`, `Repository not found`, `Connection timed out`, `Could not resolve hostname`) on a
/// line before git's generic `fatal: Could not read from remote repository.`.
#[must_use]
pub fn classify(stderr: &str) -> ErrorClass {
    let lower = stderr.to_ascii_lowercase();
    let has_any = |patterns: &[&str]| patterns.iter().any(|pattern| lower.contains(pattern));

    if has_any(&[
        "couldn't find remote ref",
        "no such remote ref",
        "not our ref",
        "server does not allow request for unadvertised object",
    ]) {
        return ErrorClass::MissingRef;
    }

    if has_any(&[
        "cannot lock ref",
        "could not lock ",
        "failed to lock ",
        "unable to lock ",
        "another git process seems to be running",
        "lock file exists",
    ]) || has_lock_create_error(&lower)
    {
        return ErrorClass::Lock;
    }

    if has_any(&[
        "authentication failed",
        "could not read username",
        "could not read password",
        "permission denied",
        "access denied",
        "invalid username or password",
        "invalid username or token",
        "bad credentials",
        "password authentication was removed",
        "host key verification failed",
        "remote host identification has changed",
        "no supported authentication methods",
        "terminal prompts disabled",
        "returned error: 401",
        "returned error: 403",
        "401 unauthorized",
        "403 forbidden",
        "http 401",
        "http 403",
    ]) {
        return ErrorClass::Auth;
    }

    if has_any(&[
        "repository not found",
        "' not found",
        "does not appear to be a git repository",
        "no such remote",
        "not a git repository",
        "returned error: 404",
        "404 not found",
        "http 404",
    ]) {
        return ErrorClass::NotFound;
    }

    if has_any(&[
        "timed out",
        "connection timeout",
        "request timeout",
        "gateway timeout",
        "read timeout",
        "timeout exceeded",
        "returned error: 408",
        "returned error: 504",
        "http 408",
        "http 504",
    ]) {
        return ErrorClass::Timeout;
    }

    if has_any(&[
        "could not resolve host",
        "temporary failure in name resolution",
        "name or service not known",
        "nodename nor servname provided",
        "connection refused",
        "connection reset",
        "connection closed",
        "network is unreachable",
        "no route to host",
        "failed to connect",
        "couldn't connect to server",
        "could not connect to server",
        "unable to connect",
        "unable to access",
        "the remote end hung up unexpectedly",
        "early eof",
        "rpc failed",
        "recv failure",
        "gnutls recv error",
        "ssl certificate problem",
        "kex_exchange_identification",
        "returned error: 429",
        "returned error: 500",
        "returned error: 502",
        "returned error: 503",
        "broken pipe",
    ]) {
        return ErrorClass::Network;
    }

    ErrorClass::Other
}

fn has_lock_create_error(lower: &str) -> bool {
    lower.lines().any(|line| {
        line.contains("unable to create ")
            && (line.contains(".lock'") || line.contains(".lock\"") || line.contains(".lock:"))
    })
}

/// Extracts the first `fatal:` or `error:` line (case-insensitive), stripping ANSI escapes and
/// normalizing control characters to spaces.
#[must_use]
pub fn extract_line(stderr: &str) -> Option<String> {
    for raw in stderr.split(['\n', '\r']) {
        let cleaned = sanitize_line(raw);
        let trimmed = cleaned.trim();
        if starts_with_ignore_ascii_case(trimmed, "fatal:") || starts_with_ignore_ascii_case(trimmed, "error:") {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Strips 7-bit/8-bit terminal escape sequences (CSI/OSC) and Unicode bidi/format controls, and
/// normalizes remaining Unicode control characters (C0, DEL, C1, line/paragraph separators) to
/// spaces.
fn sanitize_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    skip_csi(&mut chars);
                }
                Some(']') => {
                    chars.next();
                    skip_osc(&mut chars);
                }
                Some(next) if ('@'..='_').contains(&next) => {
                    chars.next();
                }
                _ => {}
            },
            '\u{009b}' => skip_csi(&mut chars),
            '\u{009d}' => skip_osc(&mut chars),
            c if c.is_control() || c.is_whitespace() => out.push(' '),
            c if is_unicode_format_or_bidi(c) => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&c) = chars.peek() {
        if (' '..='?').contains(&c) {
            chars.next();
        } else {
            if ('@'..='~').contains(&c) {
                chars.next();
            }
            break;
        }
    }
}

fn skip_osc(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        if matches!(c, '\x07' | '\u{009c}') {
            break;
        }
        if c == '\x1b' && chars.peek() == Some(&'\\') {
            chars.next();
            break;
        }
    }
}

fn is_unicode_format_or_bidi(ch: char) -> bool {
    // Complete Unicode General Category Cf (Format) set.
    matches!(
        ch,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}'
    )
}

/// Removes URL userinfo and replaces credentials and token-looking strings with `[redacted]`.
#[must_use]
pub fn redact(line: &str) -> String {
    let step1 = strip_url_userinfo(line);
    let step2 = redact_auth_headers(&step1);
    let step3 = redact_kv_secrets(&step2);
    redact_tokens(&step3)
}

/// Removes `userinfo@` from any `scheme://userinfo@host` URL, taking the last `@` in the
/// authority so usernames or passwords containing `@` or RFC 3986 sub-delimiters (`;`, `,`, `'`,
/// `)`, etc.) are removed whole.
fn strip_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find("://") {
        let sep = cursor + rel;
        let scheme_start = scan_scheme_start(bytes, cursor, sep);
        let valid_scheme = scheme_start < sep && bytes[scheme_start].is_ascii_alphabetic();
        let auth_start = sep + 3;
        if !valid_scheme {
            out.push_str(&input[cursor..auth_start]);
            cursor = auth_start;
            continue;
        }
        let auth_end = scan_authority_end(input, auth_start);
        let authority = &input[auth_start..auth_end];
        if let Some(at_rel) = authority.rfind('@') {
            out.push_str(&input[cursor..auth_start]);
            cursor = auth_start + at_rel + 1;
        } else {
            out.push_str(&input[cursor..auth_start]);
            cursor = auth_start;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn scan_scheme_start(bytes: &[u8], min: usize, sep: usize) -> usize {
    let mut start = sep;
    while start > min {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
            start -= 1;
        } else {
            break;
        }
    }
    start
}

/// RFC 3986 authority terminators (`/`, `?`, `#`), whitespace, and non-URI delimiters (`"`, `<`,
/// `>`). Sub-delimiters such as `;`, `,`, `'`, `(`, `)` are valid in userinfo and do not terminate
/// the scan.
fn scan_authority_end(input: &str, start: usize) -> usize {
    for (offset, ch) in input[start..].char_indices() {
        if ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '"' | '<' | '>') {
            return start + offset;
        }
    }
    input.len()
}

/// Redacts HTTP authorization/cookie headers, `Bearer`/`Basic` credentials, and credential-labelled
/// values (`token <val>`, `password <val>`, `token: <val>`, etc.).
fn redact_auth_headers(input: &str) -> String {
    const FULL_LINE_HEADERS: [&str; 4] = ["proxy-authorization:", "authorization:", "set-cookie:", "cookie:"];
    const AUTH_SCHEMES: [&str; 9] =
        ["bearer", "basic", "digest", "token", "negotiate", "ntlm", "hoba", "mutual", "aws4-hmac-sha256"];
    // Ordered longest-first so compound labels match before their shorter suffixes.
    const CRED_LABELS: [&str; 21] = [
        "refresh-token",
        "refresh_token",
        "private-token",
        "private_token",
        "client-secret",
        "client_secret",
        "x-auth-token",
        "access-token",
        "access_token",
        "credentials",
        "auth-token",
        "auth_token",
        "credential",
        "x-api-key",
        "password",
        "api-key",
        "api_key",
        "passwd",
        "apikey",
        "secret",
        "token",
    ];
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || !is_header_char(bytes[i - 1]);
        if at_boundary {
            let enclosing = i.checked_sub(1).and_then(|idx| match bytes[idx] {
                b'\'' => Some('\''),
                b'"' => Some('"'),
                _ => None,
            });
            if let Some(header) = FULL_LINE_HEADERS.iter().find(|h| starts_with_ignore_ascii_case(&input[i..], h)) {
                let after_header = i + header.len();
                out.push_str(&input[i..after_header]);
                let ws_end = skip_spaces(input, after_header);
                out.push_str(&input[after_header..ws_end]);
                if ws_end < bytes.len() {
                    let is_auth = header.eq_ignore_ascii_case("authorization:")
                        || header.eq_ignore_ascii_case("proxy-authorization:");
                    let rest_end = scan_header_rest_end(input, ws_end, enclosing);
                    if is_auth {
                        let word_end = scan_plain_word_end(input, ws_end).min(rest_end);
                        let word = &input[ws_end..word_end];
                        let after_ws = skip_spaces(input, word_end).min(rest_end);
                        if AUTH_SCHEMES.iter().any(|s| word.eq_ignore_ascii_case(s))
                            && after_ws > word_end
                            && after_ws < rest_end
                        {
                            out.push_str(&input[ws_end..after_ws]);
                            out.push_str(REDACTED);
                            i = rest_end;
                            continue;
                        }
                    }
                    if rest_end > ws_end {
                        out.push_str(REDACTED);
                        i = rest_end;
                        continue;
                    }
                }
                i = ws_end;
                continue;
            }
            if let Some(scheme) = ["bearer", "basic"].iter().find(|s| starts_with_ignore_ascii_case(&input[i..], s)) {
                let after_scheme = i + scheme.len();
                let ws_end = skip_spaces(input, after_scheme);
                if ws_end > after_scheme && ws_end < bytes.len() {
                    let val_end =
                        trim_unquoted_trailing_dots(input, ws_end, scan_cred_value_end(input, ws_end, enclosing));
                    let val = &input[ws_end..val_end];
                    let should_redact = val_end > ws_end
                        && (scheme.eq_ignore_ascii_case("bearer") || is_quoted(val) || looks_like_basic_cred(val));
                    if should_redact {
                        out.push_str(&input[i..ws_end]);
                        out.push_str(REDACTED);
                        i = val_end;
                        continue;
                    }
                }
            }
            if let Some(label) = CRED_LABELS.iter().find(|l| starts_with_ignore_ascii_case(&input[i..], l)) {
                let after_label = i + label.len();
                if bytes.get(after_label) == Some(&b':') {
                    let ws_end = skip_spaces(input, after_label + 1);
                    if ws_end < bytes.len() {
                        let val_end = scan_auth_payload_end(input, ws_end, enclosing);
                        let val = &input[ws_end..val_end];
                        let soft_label = label.eq_ignore_ascii_case("token") || label.eq_ignore_ascii_case("secret");
                        if val_end > ws_end && (!soft_label || looks_like_labelled_secret(val)) {
                            out.push_str(&input[i..ws_end]);
                            out.push_str(REDACTED);
                            i = val_end;
                            continue;
                        }
                    }
                } else {
                    let ws_end = skip_spaces(input, after_label);
                    if ws_end > after_label && ws_end < bytes.len() {
                        let val_end =
                            trim_unquoted_trailing_dots(input, ws_end, scan_cred_value_end(input, ws_end, enclosing));
                        let val = &input[ws_end..val_end];
                        if val_end > ws_end && looks_like_labelled_secret(val) {
                            out.push_str(&input[i..ws_end]);
                            out.push_str(REDACTED);
                            i = val_end;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scan_header_rest_end(input: &str, start: usize, enclosing: Option<char>) -> usize {
    let Some(quote) = enclosing else { return input.len() };
    let mut escaped = false;
    for (offset, ch) in input[start..].char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return start + offset;
        }
    }
    input.len()
}

fn is_header_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn skip_spaces(input: &str, mut i: usize) -> usize {
    while let Some(ch) = input[i..].chars().next() {
        if ch.is_whitespace() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

fn scan_plain_word_end(input: &str, start: usize) -> usize {
    for (offset, ch) in input[start..].char_indices() {
        if !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
            return start + offset;
        }
    }
    input.len()
}

fn scan_quoted_end(input: &str, start: usize) -> usize {
    let mut chars = input[start..].char_indices();
    let Some((_, quote)) = chars.next() else { return start };
    let mut escaped = false;
    for (offset, ch) in chars {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return start + offset + ch.len_utf8();
        }
    }
    input.len()
}

fn is_quoted(val: &str) -> bool {
    (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
        || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
}

fn trim_unquoted_trailing_dots(input: &str, start: usize, mut end: usize) -> usize {
    if is_quoted(&input[start..end]) {
        return end;
    }
    let bytes = input.as_bytes();
    while end > start && bytes[end - 1] == b'.' {
        end -= 1;
    }
    end
}

fn scan_cred_value_end(input: &str, start: usize, enclosing: Option<char>) -> usize {
    let first = input[start..].chars().next();
    if matches!(first, Some('"' | '\'')) && first != enclosing {
        return scan_quoted_end(input, start);
    }
    let mut i = start;
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap();
        if ch.is_whitespace()
            || enclosing == Some(ch)
            || matches!(ch, '<' | '>' | ')' | ']' | '}' | ',' | ';')
            || (matches!(ch, '\'' | '"') && i > start)
        {
            return i;
        }
        if ch == '=' {
            let after_eq = i + 1;
            if input[after_eq..].chars().next().is_some_and(|c| matches!(c, '"' | '\'') && Some(c) != enclosing) {
                return scan_quoted_end(input, after_eq);
            }
        }
        i += ch.len_utf8();
    }
    input.len()
}

/// Scans a single header value or a `,` / `;`-separated `key=value` parameter list (such as
/// `Digest username="alice", response="hunter2"` or `Cookie: a=1; b=2`).
fn scan_auth_payload_end(input: &str, start: usize, enclosing: Option<char>) -> usize {
    let mut end = scan_cred_value_end(input, start, enclosing);
    let bytes = input.as_bytes();
    while end < bytes.len() && matches!(bytes[end], b',' | b';') {
        let next = skip_spaces(input, end + 1);
        if next >= bytes.len() {
            break;
        }
        let item_end = scan_cred_value_end(input, next, enclosing);
        if item_end > next && input[next..item_end].contains('=') {
            end = item_end;
        } else {
            break;
        }
    }
    trim_unquoted_trailing_dots(input, start, end)
}

fn looks_like_labelled_secret(val: &str) -> bool {
    if is_quoted(val) {
        return val.len() > 2;
    }
    let trimmed = val.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.contains("://") {
        return false;
    }
    // Redact values following an unambiguous credential label regardless of character mix,
    // excluding only recognized English prose and git-error nouns/verbs.
    !is_credential_prose_word(trimmed)
}

fn is_credential_prose_word(word: &str) -> bool {
    if !word.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let lower = word.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "a" | "accepted"
            | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "auth"
            | "authentication"
            | "by"
            | "cache"
            | "can"
            | "cannot"
            | "check"
            | "configured"
            | "could"
            | "denied"
            | "disabled"
            | "empty"
            | "enabled"
            | "error"
            | "errors"
            | "expected"
            | "expired"
            | "failed"
            | "file"
            | "files"
            | "for"
            | "found"
            | "from"
            | "had"
            | "has"
            | "have"
            | "helper"
            | "helpers"
            | "in"
            | "invalid"
            | "is"
            | "lock"
            | "locked"
            | "manager"
            | "may"
            | "might"
            | "mismatch"
            | "missing"
            | "must"
            | "needed"
            | "no"
            | "none"
            | "not"
            | "of"
            | "on"
            | "or"
            | "prompt"
            | "prompts"
            | "provided"
            | "refresh"
            | "rejected"
            | "required"
            | "revoked"
            | "set"
            | "should"
            | "store"
            | "supplied"
            | "that"
            | "the"
            | "this"
            | "timed"
            | "timeout"
            | "to"
            | "too"
            | "unavailable"
            | "unexpected"
            | "unknown"
            | "unreachable"
            | "unset"
            | "unsupported"
            | "verification"
            | "was"
            | "were"
            | "will"
            | "with"
            | "would"
    )
}

fn looks_like_basic_cred(val: &str) -> bool {
    val.len() >= 8
        && val.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
        && (val.ends_with('=')
            || val.bytes().any(|b| b.is_ascii_digit())
            || (val.bytes().any(|b| b.is_ascii_uppercase()) && val.bytes().any(|b| b.is_ascii_lowercase())))
}

/// Redacts `key=value` assignments (including URL query parameters and quoted values) for
/// credential-named keys.
fn redact_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find('=') {
        let eq = cursor + rel;
        let mut key_start = eq;
        while key_start > cursor {
            let b = bytes[key_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') {
                key_start -= 1;
            } else {
                break;
            }
        }
        let key = &input[key_start..eq];
        let val_start = eq + 1;
        if is_secret_key(key) && val_start < bytes.len() {
            let val_end = scan_kv_value_end(input, val_start);
            if val_end > val_start {
                out.push_str(&input[cursor..val_start]);
                out.push_str(REDACTED);
                cursor = val_end;
                continue;
            }
        }
        out.push_str(&input[cursor..val_start]);
        cursor = val_start;
    }
    out.push_str(&input[cursor..]);
    out
}

fn is_secret_key(key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    let lower = key.to_ascii_lowercase();
    let exact = matches!(
        lower.as_str(),
        "token"
            | "password"
            | "passwd"
            | "pwd"
            | "pass"
            | "secret"
            | "apikey"
            | "credential"
            | "credentials"
            | "auth"
            | "sig"
            | "signature"
            | "bearer"
            | "x-amz-security-token"
            | "x-amz-signature"
            | "x-amz-credential"
    );
    exact
        || ["_token", "-token", "_secret", "-secret", "_password", "-password", "_passwd", "_key", "-key"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

fn scan_kv_value_end(input: &str, start: usize) -> usize {
    if matches!(input[start..].chars().next(), Some('"' | '\'')) {
        return scan_quoted_end(input, start);
    }
    for (offset, ch) in input[start..].char_indices() {
        if ch.is_whitespace() || matches!(ch, '&' | '#' | '\'' | '"' | '<' | '>' | ')' | ']' | '}' | ',' | ';') {
            return start + offset;
        }
    }
    input.len()
}

/// Replaces standalone or path-embedded token-looking strings with `[redacted]`.
fn redact_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap();
        if !is_token_char(ch) {
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        while i < input.len() {
            let c = input[i..].chars().next().unwrap();
            if is_token_char(c) {
                i += c.len_utf8();
            } else {
                break;
            }
        }
        let token = &input[start..i];
        let trimmed = token.trim_end_matches('.');
        let trailing = &token[trimmed.len()..];
        if is_secret_token(trimmed) {
            out.push_str(REDACTED);
            out.push_str(trailing);
        } else if trimmed.contains('/') {
            let mut first = true;
            for seg in trimmed.split('/') {
                if !first {
                    out.push('/');
                }
                first = false;
                if is_secret_token(seg) {
                    out.push_str(REDACTED);
                } else {
                    out.push_str(seg);
                }
            }
            out.push_str(trailing);
        } else {
            out.push_str(token);
        }
    }
    out
}

fn is_secret_token(token: &str) -> bool {
    is_jwt(token) || has_known_secret_prefix(token) || is_hex_secret(token) || looks_like_opaque_secret(token)
}

fn is_hex_secret(token: &str) -> bool {
    token.len() >= 32 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+' | '/' | '=')
}

fn has_known_secret_prefix(token: &str) -> bool {
    const SHORT_PREFIXES: [(&str, usize); 20] = [
        ("ghp_", 6),
        ("gho_", 6),
        ("ghu_", 6),
        ("ghs_", 6),
        ("ghr_", 6),
        ("github_pat_", 6),
        ("glpat-", 6),
        ("gloas-", 6),
        ("gldt-", 6),
        ("glrt-", 6),
        ("glcbt-", 6),
        ("glptt-", 6),
        ("glsoat-", 6),
        ("glimt-", 6),
        ("glagent-", 6),
        ("xoxb-", 6),
        ("xoxp-", 6),
        ("xoxa-", 6),
        ("xoxr-", 6),
        ("xoxs-", 6),
    ];
    for (prefix, min_rest) in SHORT_PREFIXES {
        if let Some(rest) = token.strip_prefix(prefix) {
            if rest.len() >= min_rest && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                return true;
            }
        }
    }
    const LONG_PREFIXES: [(&str, usize); 11] = [
        ("npm_", 12),
        ("pypi-", 12),
        ("hf_", 12),
        ("sk-", 16),
        ("sk_", 16),
        ("rk_", 16),
        ("pk_", 16),
        ("ATBB", 12),
        ("ATATT", 12),
        ("AIza", 20),
        ("ya29.", 12),
    ];
    for (prefix, min_rest) in LONG_PREFIXES {
        if let Some(rest) = token.strip_prefix(prefix) {
            if rest.len() >= min_rest
                && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'='))
            {
                return true;
            }
        }
    }
    const AWS_PREFIXES: [&str; 7] = ["AKIA", "ASIA", "AIDA", "AROA", "AIPA", "ANPA", "ANVA"];
    for prefix in AWS_PREFIXES {
        if let Some(rest) = token.strip_prefix(prefix) {
            if rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn is_jwt(token: &str) -> bool {
    let mut parts = token.split('.');
    let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let b64url = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    a.starts_with("eyJ") && a.len() >= 6 && b.starts_with("eyJ") && b.len() >= 6 && b64url(a) && b64url(b) && b64url(c)
}

fn looks_like_opaque_secret(token: &str) -> bool {
    if token.len() < 24 || token.starts_with('/') || token.contains('.') {
        return false;
    }
    if token.contains('/') && !token.ends_with('=') {
        // Only treat slash-containing strings as base64 secrets when they look like compact base64
        // (no lowercase-word path segments, high mixed-class density).
        if token.split('/').any(|seg| seg.len() >= 4 && seg.bytes().all(|b| b.is_ascii_lowercase())) {
            return false;
        }
    }
    let mut has_upper = false;
    let mut has_lower = false;
    let mut has_digit = false;
    let mut transitions = 0usize;
    let mut prev_kind = 0u8;
    for b in token.bytes() {
        let kind = if b.is_ascii_uppercase() {
            has_upper = true;
            1
        } else if b.is_ascii_lowercase() {
            has_lower = true;
            2
        } else if b.is_ascii_digit() {
            has_digit = true;
            3
        } else if matches!(b, b'_' | b'-' | b'+' | b'/' | b'=') {
            4
        } else {
            return false;
        };
        if prev_kind != 0 && prev_kind != kind {
            transitions += 1;
        }
        prev_kind = kind;
    }
    if has_upper && has_lower && has_digit && (transitions >= 4 || token.ends_with('=')) {
        return true;
    }
    token.len() >= 28
        && has_digit
        && (has_upper ^ has_lower)
        && token.bytes().all(|b| b.is_ascii_alphanumeric())
        && transitions >= 6
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes, appending `...` when cut.
#[must_use]
pub fn cap(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes <= ELLIPSIS.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut end = max_bytes - ELLIPSIS.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + ELLIPSIS.len());
    out.push_str(&text[..end]);
    out.push_str(ELLIPSIS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_every_error_class() {
        let cases = [
            ("fatal: couldn't find remote ref feat/deleted\n", ErrorClass::MissingRef),
            ("error: no such remote ref 0123456789abcdef\n", ErrorClass::MissingRef),
            ("fatal: remote error: upload-pack: not our ref 0123456789abcdef\n", ErrorClass::MissingRef),
            ("fatal: couldn't find remote ref feat/auth-lock-timeout\n", ErrorClass::MissingRef),
            ("error: cannot lock ref 'refs/remotes/origin/main': is at 1111 but expected 2222\n", ErrorClass::Lock),
            ("fatal: Unable to create '/srv/acme/.git/packed-refs.lock': File exists.\n", ErrorClass::Lock),
            ("Another git process seems to be running in this repository\n", ErrorClass::Lock),
            ("fatal: Authentication failed for 'https://github.com/acme/widgets.git/'\n", ErrorClass::Auth),
            ("fatal: could not read Username for 'https://github.com': terminal prompts disabled\n", ErrorClass::Auth),
            (
                "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n",
                ErrorClass::Auth,
            ),
            ("Host key verification failed.\nfatal: Could not read from remote repository.\n", ErrorClass::Auth),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': The requested URL returned error: 403\n",
                ErrorClass::Auth,
            ),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': The requested URL returned error: 401\n",
                ErrorClass::Auth,
            ),
            (
                "remote: Repository not found.\nfatal: repository 'https://github.com/acme/missing.git/' not found\n",
                ErrorClass::NotFound,
            ),
            ("ERROR: Repository not found.\nfatal: Could not read from remote repository.\n", ErrorClass::NotFound),
            (
                "fatal: '/srv/acme/missing.git' does not appear to be a git repository\nfatal: Could not read from remote repository.\n",
                ErrorClass::NotFound,
            ),
            (
                "fatal: unable to access 'https://github.com/acme/missing.git/': The requested URL returned error: 404\n",
                ErrorClass::NotFound,
            ),
            ("fatal: No such remote 'upstream'\n", ErrorClass::NotFound),
            (
                "ssh: connect to host github.com port 22: Connection timed out\nfatal: Could not read from remote repository.\n",
                ErrorClass::Timeout,
            ),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': Operation timed out after 30000 milliseconds\n",
                ErrorClass::Timeout,
            ),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': The requested URL returned error: 504\n",
                ErrorClass::Timeout,
            ),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': Could not resolve host: github.com\n",
                ErrorClass::Network,
            ),
            (
                "ssh: Could not resolve hostname example.invalid: Name or service not known\nfatal: Could not read from remote repository.\n",
                ErrorClass::Network,
            ),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': Failed to connect to github.com port 443: Connection refused\n",
                ErrorClass::Network,
            ),
            ("fatal: the remote end hung up unexpectedly\n", ErrorClass::Network),
            (
                "fatal: unable to access 'https://github.com/acme/widgets.git/': SSL certificate problem\n",
                ErrorClass::Network,
            ),
            ("fatal: refusing to fetch into branch 'refs/heads/main'\n", ErrorClass::Other),
            ("", ErrorClass::Other),
        ];
        for (stderr, expected) in cases {
            assert_eq!(classify(stderr), expected, "stderr: {stderr:?}");
        }
    }

    #[test]
    fn extracts_first_fatal_or_error_line() {
        let stderr = "From https://github.com/acme/widgets\n * [new branch] main -> origin/main\nerror: cannot lock ref 'refs/remotes/origin/main'\nfatal: second\n";
        assert_eq!(extract_line(stderr).as_deref(), Some("error: cannot lock ref 'refs/remotes/origin/main'"));
        assert_eq!(
            extract_line("progress 50%\rfatal: couldn't find remote ref main\n").as_deref(),
            Some("fatal: couldn't find remote ref main")
        );
        assert_eq!(
            extract_line("ERROR: Repository not found.\nfatal: Could not read\n").as_deref(),
            Some("ERROR: Repository not found.")
        );
        assert_eq!(extract_line("\x1b[31mfatal:\x1b[0m bad\tref\n").as_deref(), Some("fatal: bad ref"));
        assert_eq!(
            extract_line("fatal: control \u{009b}31mred\u{202e}text\u{0085}ok\n").as_deref(),
            Some("fatal: control redtext ok")
        );
        assert_eq!(
            extract_line("fatal: \x1b]0;title\x07bidi\u{2066}hidden\u{2069}\n").as_deref(),
            Some("fatal: bidihidden")
        );
        assert_eq!(extract_line("fatal: cf \u{180e}a\u{fff9}b\u{fffa}c\u{fffb}d\n").as_deref(), Some("fatal: cf abcd"));
        assert_eq!(extract_line("just a warning\nno fatal line here\n"), None);
        assert_eq!(extract_line(""), None);
    }

    #[test]
    fn redacts_url_userinfo_and_tokens() {
        assert_eq!(
            redact("fatal: Authentication failed for 'https://user:token@host/acme/widgets.git/'"),
            "fatal: Authentication failed for 'https://host/acme/widgets.git/'"
        );
        assert_eq!(
            redact(
                "fatal: unable to access 'https://ghp_1234567890abcdef1234567890abcdef@github.com/acme/widgets.git/'"
            ),
            "fatal: unable to access 'https://github.com/acme/widgets.git/'"
        );
        assert_eq!(
            redact("fatal: unable to access 'https://alice@example.com:p@ss@host:8443/repo.git'"),
            "fatal: unable to access 'https://host:8443/repo.git'"
        );
        assert_eq!(
            redact("fatal: unable to access 'https://user:tok;en,p(1)@host/acme/widgets.git/'"),
            "fatal: unable to access 'https://host/acme/widgets.git/'"
        );
        assert_eq!(
            redact("fatal: unable to access 'https://user:p'ss;1,2@host/acme/widgets.git/'"),
            "fatal: unable to access 'https://host/acme/widgets.git/'"
        );
        assert_eq!(
            redact("fatal: failed (https://user:tok),en@host/repo.git)"),
            "fatal: failed (https://host/repo.git)"
        );
        assert_eq!(
            redact("fatal: failed 'https://user:tok',en@host/repo.git'"),
            "fatal: failed 'https://host/repo.git'"
        );
        assert_eq!(
            redact("fatal: unable to access https://user:p;s,s@[::1]:8080/repo.git"),
            "fatal: unable to access https://[::1]:8080/repo.git"
        );
        assert_eq!(
            redact("fatal: could not read Password for 'https://alice@github.com': terminal prompts disabled"),
            "fatal: could not read Password for 'https://github.com': terminal prompts disabled"
        );
        assert_eq!(
            redact("fatal: unable to access 'https://host/repo.git?access_token=s3cr3t&ref=main'"),
            "fatal: unable to access 'https://host/repo.git?access_token=[redacted]&ref=main'"
        );
        assert_eq!(
            redact("error: Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.sig123456 rejected"),
            "error: Authorization: Bearer [redacted]"
        );
        assert_eq!(redact("error: Authorization: Bearer \"short-secret\""), "error: Authorization: Bearer [redacted]");
        assert_eq!(
            redact("error: Authorization: Digest username=\"alice\", response=\"hunter2\""),
            "error: Authorization: Digest [redacted]"
        );
        assert_eq!(
            redact("error: Authorization: Digest username=\"alice\", realm=\"git\", response=\"hunter2\" failed"),
            "error: Authorization: Digest [redacted]"
        );
        assert_eq!(redact("error: Authorization: NewAuth huntertwo failed"), "error: Authorization: [redacted]");
        assert_eq!(
            redact("error: header 'Authorization: NewAuth huntertwo' failed"),
            "error: header 'Authorization: [redacted]' failed"
        );
        assert_eq!(redact("error: Bearer \"short-secret\" rejected"), "error: Bearer [redacted] rejected");
        assert_eq!(redact("error: Cookie: session=\"abc123\"; csrf=xyz789"), "error: Cookie: [redacted]");
        assert_eq!(
            redact("error: Proxy-Authorization: Basic dXNlcjpwYXNz failed"),
            "error: Proxy-Authorization: Basic [redacted]"
        );
        assert_eq!(
            redact("fatal: token 0123456789abcdef0123456789abcdef01234567 rejected"),
            "fatal: token [redacted] rejected"
        );
        assert_eq!(redact("fatal: token huntertwo rejected"), "fatal: token [redacted] rejected");
        assert_eq!(redact("fatal: password secret rejected"), "fatal: password [redacted] rejected");
        assert_eq!(redact("fatal: token: huntertwo rejected"), "fatal: token: [redacted] rejected");
        assert_eq!(redact("fatal: credentials: huntertwo"), "fatal: credentials: [redacted]");
        assert_eq!(redact("fatal: credential: huntertwo"), "fatal: credential: [redacted]");
        assert_eq!(redact("fatal: access-token: huntertwo"), "fatal: access-token: [redacted]");
        assert_eq!(redact("fatal: auth-token: huntertwo"), "fatal: auth-token: [redacted]");
        assert_eq!(redact("fatal: password:huntertwo"), "fatal: password:[redacted]");
        assert_eq!(redact("fatal: credentials:\u{00a0}huntertwo"), "fatal: credentials:\u{00a0}[redacted]");
        assert_eq!(redact("fatal: password\u{00a0}huntertwo"), "fatal: password\u{00a0}[redacted]");
        assert_eq!(
            Failure::from_stderr("fatal: credentials:\u{00a0}huntertwo\n".as_bytes()).stderr.as_deref(),
            Some("fatal: credentials: [redacted]")
        );
        assert_eq!(
            Failure::from_stderr("fatal: password\u{00a0}huntertwo\n".as_bytes()).stderr.as_deref(),
            Some("fatal: password [redacted]")
        );
        assert_eq!(
            Failure::from_stderr("fatal: Authorization:\u{00a0}Bearer\u{2003}huntertwo\n".as_bytes()).stderr.as_deref(),
            Some("fatal: Authorization: Bearer [redacted]")
        );
        assert_eq!(redact("fatal: invalid token: expired"), "fatal: invalid token: expired");
        assert_eq!(redact("fatal: rejected 0123456789abcdef0123456789abcdef"), "fatal: rejected [redacted]");
        assert_eq!(redact("fatal: token \"my-short-secret\" rejected"), "fatal: token [redacted] rejected");
        assert_eq!(
            redact("fatal: invalid token for 'https://github.com/acme/widgets.git'"),
            "fatal: invalid token for 'https://github.com/acme/widgets.git'"
        );
        assert_eq!(
            redact("fatal: Support for password authentication was removed"),
            "fatal: Support for password authentication was removed"
        );
        assert_eq!(
            redact("fatal: token ghp_abcdef1234567890abcdef1234567890abcd rejected"),
            "fatal: token [redacted] rejected"
        );
        assert_eq!(redact("fatal: token ghp_abcdef1234567890abcdef1234567890abcd."), "fatal: token [redacted].");
        assert_eq!(redact("fatal: token glpat-abcdef1234567890abcd rejected"), "fatal: token [redacted] rejected");
        assert_eq!(redact("fatal: key AKIAIOSFODNN7EXAMPLE rejected"), "fatal: key [redacted] rejected");
        assert_eq!(redact("fatal: opaque aB3dE6gH9jK2mN5pQ8rS1tU4vW7x rejected"), "fatal: opaque [redacted] rejected");
        assert_eq!(redact("fatal: opaque aB3dE6gH9jK2mN5pQ8rS1tU4vW7x."), "fatal: opaque [redacted].");
        assert_eq!(
            redact("error: password: my-secret-value and api_key: supersecret"),
            "error: password: [redacted] and api_key: [redacted]"
        );
        assert_eq!(redact("error: password=\"my secret pass\" failed"), "error: password=[redacted] failed");
        assert_eq!(
            redact("fatal: proxy http://u1:p1@proxy:8080/ to https://u2:p2@host/repo.git"),
            "fatal: proxy http://proxy:8080/ to https://host/repo.git"
        );
        assert_eq!(redact("fatal: HTTP Basic: Access denied"), "fatal: HTTP Basic: Access denied");
        assert_eq!(
            redact(
                "error: cannot lock ref 'refs/remotes/origin/main': is at 0123456789abcdef0123456789abcdef01234567 but expected fedcba9876543210fedcba9876543210fedcba98"
            ),
            "error: cannot lock ref 'refs/remotes/origin/main': is at [redacted] but expected [redacted]"
        );
    }

    #[test]
    fn caps_length_on_utf8_boundaries_after_redaction() {
        let short = "fatal: couldn't find remote ref main";
        assert_eq!(cap(short, MAX_STDERR_BYTES), short);

        let long = format!("fatal: {}", "a".repeat(300));
        let capped = cap(&long, MAX_STDERR_BYTES);
        assert_eq!(capped.len(), MAX_STDERR_BYTES);
        assert!(capped.ends_with("..."), "{capped}");

        let utf8 = format!("fatal: {}", "é".repeat(150));
        let capped_utf8 = cap(&utf8, MAX_STDERR_BYTES);
        assert!(capped_utf8.len() <= MAX_STDERR_BYTES);
        assert!(capped_utf8.ends_with("..."));

        // Redaction runs before capping so a credential near the cap is never half-leaked.
        let near_cap =
            format!("fatal: {} 'https://user:supersecretpassword12345@host/acme/widgets.git/'", "x".repeat(180));
        let failure = Failure::from_stderr(near_cap.as_bytes());
        let logged = failure.stderr.unwrap();
        assert!(logged.len() <= MAX_STDERR_BYTES);
        assert!(!logged.contains("supersecret"), "{logged}");
        assert!(!logged.contains("user:"), "{logged}");
    }

    #[test]
    fn error_class_round_trips_and_orders_alphabetically() {
        let names: Vec<_> = ErrorClass::ALL.iter().map(|c| c.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for class in ErrorClass::ALL {
            assert_eq!(ErrorClass::from_log_str(class.as_str()), class);
        }
        assert_eq!(ErrorClass::from_log_str("future-class"), ErrorClass::Other);
    }
}
