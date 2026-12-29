//! Shared, offline-safe helpers for locating `dsh` and building its child PATH.
//!
//! All ACP probes historically carried six identical copies of these helpers.
//! `DSH_BIN` wins, ambient `PATH` is never consulted, and every returned path
//! is absolute. This module is included from each binary with
//! `#[path = "../acp_launch.rs"] mod acp_launch;`; it is not a Cargo target.
//!
//! Redaction, stderr correlation and `flush` are shared here as well. `flush`
//! routes through `emit`, whose production fallback is `eprintln!`, so the
//! observable stdout/stderr split is unchanged across all six binaries.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// System dirs safe to expose to `dsh` and its children. `node` for the
/// `#!/usr/bin/env node` shebang lives in `/usr/bin`.
pub(crate) const MINIMAL_PATH_DIRS: &[&str] = &["/usr/local/bin", "/usr/bin", "/bin"];

/// Absolute directories searched for `dsh` when `DSH_BIN` is unset.
/// The ambient `PATH` is intentionally never consulted.
pub(crate) fn trusted_dsh_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // Only absolute home paths contribute user directories; relative or empty
    // values are ignored so every candidate stays absolute (no hijackable
    // relative dir can slip in via a poisoned HOME).
    if let Some(home) = home.filter(|home| home.is_absolute()) {
        dirs.push(home.join(".npm-global/bin"));
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".local/share/mise/shims"));
        dirs.push(home.join("bin"));
    }
    dirs.extend(MINIMAL_PATH_DIRS.iter().map(PathBuf::from));
    dirs
}

/// Ordered absolute candidates for `dsh`. `DSH_BIN` wins; a relative value is
/// resolved against `cwd`, so every candidate is absolute.
pub(crate) fn dsh_candidates(
    dsh_bin: Option<&Path>,
    cwd: &Path,
    search_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(bin) = dsh_bin.filter(|bin| !bin.as_os_str().is_empty()) {
        candidates.push(if bin.is_absolute() {
            bin.to_path_buf()
        } else {
            cwd.join(bin)
        });
    }
    candidates.extend(search_dirs.iter().map(|dir| dir.join("dsh")));
    candidates
}

/// Resolve `dsh` to the first existing absolute candidate.
pub(crate) fn resolve_dsh_from(
    dsh_bin: Option<&Path>,
    cwd: &Path,
    search_dirs: &[PathBuf],
) -> Result<PathBuf, String> {
    dsh_candidates(dsh_bin, cwd, search_dirs)
        .into_iter()
        .find(|path| {
            if !path.is_file() {
                return false;
            }
            // On Unix, a file must also carry an execute bit to be usable as
            // `dsh`; otherwise skip it and try the next candidate.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                match path.metadata() {
                    Ok(meta) => meta.permissions().mode() & 0o111 != 0,
                    Err(_) => false,
                }
            }
            #[cfg(not(unix))]
            {
                true
            }
        })
        .ok_or_else(|| {
            "dsh executable not found in trusted locations; set DSH_BIN to its absolute path"
                .to_owned()
        })
}

/// Minimal `PATH` for the child: the resolved binary's own directory (so
/// sibling helpers and the `node` shebang resolve) plus fixed system dirs.
pub(crate) fn minimal_child_path(dsh_path: &Path) -> Result<OsString, String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(parent) = dsh_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        dirs.push(parent.to_path_buf());
    }
    dirs.extend(MINIMAL_PATH_DIRS.iter().map(PathBuf::from));
    std::env::join_paths(&dirs).map_err(|error| format!("cannot build PATH: {error}"))
}

/// Resolve from the process environment into `(absolute dsh path, child PATH)`.
pub(crate) fn dsh_command_parts() -> Result<(PathBuf, OsString), String> {
    let dsh_bin = std::env::var_os("DSH_BIN").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cwd = std::env::current_dir().map_err(|error| format!("cannot read cwd: {error}"))?;
    let dsh_path = resolve_dsh_from(dsh_bin.as_deref(), &cwd, &trusted_dsh_dirs(home.as_deref()))?;
    let child_path = minimal_child_path(&dsh_path)?;
    Ok((dsh_path, child_path))
}

// ---- Secret redaction -----------------------------------------------------

/// Characters that can wrap a key or a value in a URL / JSON / shell log line.
pub(crate) const REDACTION_WRAPPERS: &[char] =
    &['"', '\'', '`', '(', ')', '[', ']', '{', '}', ',', '\\'];

/// Reduce the left-hand side of a `key=value` / `key:value` token to a bare
/// key. Wrappers are stripped from both ends first, then the last URL/JSON
/// separator is dropped, so `?token`, `#access_token`, `"api_key"`, `{"api_key"`
/// and `['access_token']` all match the same key list. Kept pure so URL / JSON /
/// quoted boundaries are regression-testable without a subprocess.
pub(crate) fn redaction_key(raw: &str) -> &str {
    let unwrapped = raw.trim_matches(|c: char| REDACTION_WRAPPERS.contains(&c));
    unwrapped
        .rfind(['?', '&', '#', ';', '(', '[', '{'])
        .map_or(unwrapped, |index| &unwrapped[index + 1..])
}

/// Mask credential-like values in a subprocess log line.
///
/// A pure function: the redaction policy must be testable without spawning
/// `dsh` or touching the ambient environment.
fn redact_url_userinfo(token: &str) -> std::borrow::Cow<'_, str> {
    let Some(scheme_pos) = token.find("://") else {
        return std::borrow::Cow::Borrowed(token);
    };
    let raw_prefix = &token[..scheme_pos];
    let scheme_part = raw_prefix
        .rsplit(['=', ':'])
        .next()
        .unwrap_or(raw_prefix)
        .trim_start_matches(|c: char| REDACTION_WRAPPERS.contains(&c));
    if scheme_part.is_empty()
        || !scheme_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return std::borrow::Cow::Borrowed(token);
    }
    let after_scheme = scheme_pos + 3;
    let authority_end = token[after_scheme..]
        .find(['/', '?', '#'])
        .map_or(token.len(), |i| after_scheme + i);
    let Some(at_rel) = token[after_scheme..authority_end].rfind('@') else {
        return std::borrow::Cow::Borrowed(token);
    };
    let at_pos = after_scheme + at_rel;
    let mut masked = String::with_capacity(token.len());
    masked.push_str(&token[..after_scheme]);
    masked.push_str("[REDACTED]");
    masked.push_str(&token[at_pos..]);
    std::borrow::Cow::Owned(masked)
}

const SECRET_KEYS: &[&str] = &[
    "api_key",
    "api-key",
    "apikey",
    "access_token",
    "access-token",
    "refresh_token",
    "refresh-token",
    "token",
    "api_token",
    "auth_token",
    "session_token",
    "id_token",
    "client_secret",
    "api_secret",
    "private_key",
    "secret",
    "password",
    "authorization",
    "credential",
    "x-api-key",
    "x-api-token",
];

/// Namespaced credential keys (`DEEPSEEK_API_KEY`, `GITHUB_TOKEN`,
/// `AWS_SECRET_ACCESS_KEY`) never equal an entry of [`SECRET_KEYS`], so the
/// tail of the key is compared as well. Suffixes keep ordinary keys such as
/// `max_tokens`, `tokenizer` or `keyboard` untouched.
const SECRET_KEY_SUFFIXES: &[&str] = &[
    "_api_key",
    "-api-key",
    "_apikey",
    "_secret_key",
    "-secret-key",
    "_secret",
    "-secret",
    "_token",
    "-token",
    "_password",
    "-password",
    "_passwd",
    "-passwd",
    "_credential",
    "-credential",
    "_private_key",
    "-private-key",
    "_access_key",
    "-access-key",
];

/// `PASSWORD` also leads or sits in the middle of a key (`PASSWORD_FILE`,
/// `db_password_hash`), so these are matched anywhere.
const SECRET_KEY_INFIXES: &[&str] = &["password", "passwd"];

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEYS.iter().any(|candidate| lower == *candidate)
        || SECRET_KEY_SUFFIXES
            .iter()
            .any(|suffix| lower.ends_with(suffix))
        || SECRET_KEY_INFIXES.iter().any(|infix| lower.contains(infix))
}

fn is_auth_scheme(raw: &str) -> bool {
    let bare = raw.trim_matches(|c: char| REDACTION_WRAPPERS.contains(&c));
    bare.eq_ignore_ascii_case("bearer") || bare.eq_ignore_ascii_case("basic")
}

fn is_bare_secret(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    let bare = lower.trim_matches(|c: char| REDACTION_WRAPPERS.contains(&c));
    bare.starts_with("sk-")
        || bare.starts_with("nvapi-")
        || bare.starts_with("ghp_")
        || bare.starts_with("gho_")
        || bare.starts_with("ghu_")
        || bare.starts_with("ghs_")
        || bare.starts_with("ghr_")
        || bare.starts_with("github_pat_")
        || (bare.len() == 20 && bare.starts_with("akia"))
}

fn redact_query_token(token: &str) -> Option<String> {
    let has_inner_query_sep =
        token.contains(['&', ';']) || token.find(['?', '#']).is_some_and(|i| i > 0);
    if !(has_inner_query_sep && token.contains('=')) {
        return None;
    }
    let mut rebuilt = String::with_capacity(token.len());
    let mut any_masked = false;
    for chunk in token.split_inclusive(['?', '&', '#', ';']) {
        let (segment, sep) = match chunk.strip_suffix(['?', '&', '#', ';']) {
            Some(s) => (s, &chunk[s.len()..]),
            None => (chunk, ""),
        };
        match segment.split_once('=') {
            Some((k, v)) if is_secret_key(redaction_key(k)) || is_bare_secret(v) => {
                rebuilt.push_str(k);
                rebuilt.push_str("=[REDACTED]");
                any_masked = true;
            }
            _ => rebuilt.push_str(segment),
        }
        rebuilt.push_str(sep);
    }
    any_masked.then_some(rebuilt)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NextTokenAction {
    None,
    ConsumeUnlessScheme,
    ConsumeAlways,
}

fn redact_structured_token(token: &str) -> Option<(String, NextTokenAction)> {
    if !token.contains([',', '{', '[']) {
        return None;
    }
    let mut rebuilt = String::with_capacity(token.len());
    let mut any_masked = false;
    let mut next_action = NextTokenAction::None;
    let mut chunks = token.split_inclusive([',', '{', '[']).peekable();
    while let Some(chunk) = chunks.next() {
        let is_last = chunks.peek().is_none();
        let (raw_segment, trailing_sep) = match chunk.strip_suffix([',', '{', '[']) {
            Some(s) => (s, &chunk[s.len()..]),
            None => (chunk, ""),
        };
        let seg_owned = redact_url_userinfo(raw_segment);
        if matches!(seg_owned, std::borrow::Cow::Owned(_)) {
            any_masked = true;
        }
        let seg = seg_owned.as_ref();

        let mut seg_masked = false;
        // Check `:` before `=` so JSON fields whose values contain `=`/`&`
        // (e.g. `"secret":"a=b&c=d"`) mask the entire value instead of falling
        // through to query splitting.
        for sep in [':', '='] {
            if let Some((raw_key, value)) = seg.split_once(sep) {
                if sep == '=' && raw_key.contains(['?', '&', '#', ';']) {
                    continue;
                }
                let key = redaction_key(raw_key);
                if is_secret_key(key) {
                    rebuilt.push_str(raw_key);
                    rebuilt.push(sep);
                    rebuilt.push_str("[REDACTED]");
                    if is_last && trailing_sep.is_empty() {
                        if value.is_empty() {
                            next_action = NextTokenAction::ConsumeUnlessScheme;
                        } else if is_auth_scheme(value) {
                            next_action = NextTokenAction::ConsumeAlways;
                        }
                    }
                    any_masked = true;
                    seg_masked = true;
                    break;
                }
                if is_bare_secret(value) {
                    rebuilt.push_str(raw_key);
                    rebuilt.push(sep);
                    rebuilt.push_str("[REDACTED]");
                    any_masked = true;
                    seg_masked = true;
                    break;
                }
            }
        }
        if !seg_masked {
            if let Some(masked_query) = redact_query_token(seg) {
                rebuilt.push_str(&masked_query);
                any_masked = true;
            } else if is_bare_secret(seg) {
                rebuilt.push_str("[REDACTED]");
                any_masked = true;
            } else {
                rebuilt.push_str(seg);
            }
        }
        rebuilt.push_str(trailing_sep);
    }
    any_masked.then_some((rebuilt, next_action))
}

pub(crate) fn redact_secrets(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut tokens = line.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        if !out.is_empty() {
            out.push(' ');
        }
        let token_owned = redact_url_userinfo(token);
        let token = token_owned.as_ref();
        // `Bearer <token>` / `Basic <base64>` and their quoted/JSON forms.
        if is_auth_scheme(token) && tokens.peek().is_some() {
            let _ = tokens.next();
            out.push_str("[REDACTED]");
            continue;
        }
        // Compact JSON objects/arrays and comma-delimited key-value lists.
        if let Some((masked_structured, action)) = redact_structured_token(token) {
            out.push_str(&masked_structured);
            match action {
                NextTokenAction::None => {}
                NextTokenAction::ConsumeAlways => {
                    let _ = tokens.next();
                }
                NextTokenAction::ConsumeUnlessScheme => {
                    let next_is_scheme = tokens.peek().is_some_and(|next| is_auth_scheme(next));
                    if !next_is_scheme {
                        let _ = tokens.next();
                    }
                }
            }
            continue;
        }
        // URL query strings, fragments, and matrix/semicolon params: mask every
        // secret parameter, not just the first `key=value` pair.
        if let Some(masked_query) = redact_query_token(token) {
            out.push_str(&masked_query);
            continue;
        }
        let mut masked = false;
        for sep in ['=', ':'] {
            if let Some((raw_key, value)) = token.split_once(sep) {
                let key = redaction_key(raw_key);
                if is_secret_key(key) {
                    out.push_str(key);
                    out.push(sep);
                    out.push_str("[REDACTED]");
                    // `password:` / `api_key=` / `token:` carry no value in
                    // this token: the next whitespace-separated token is the
                    // value. Consume it just like the scheme arm does. A
                    // `Bearer`/`Basic` marker in the next token is left to
                    // that arm so the existing `Authorization: Bearer <token>`
                    // output stays unchanged. An inline scheme value
                    // (`api_key=Bearer <jwt>`, `Authorization=Basic <b64>`)
                    // must consume the following credential token.
                    let next_is_scheme = tokens.peek().is_some_and(|next| is_auth_scheme(next));
                    let consume = if value.is_empty() {
                        !next_is_scheme
                    } else {
                        is_auth_scheme(value)
                    };
                    if consume {
                        let _ = tokens.next();
                    }
                    masked = true;
                    break;
                }
                if is_bare_secret(value) {
                    out.push_str(raw_key);
                    out.push(sep);
                    out.push_str("[REDACTED]");
                    masked = true;
                    break;
                }
            }
        }
        if masked {
            continue;
        }
        // `api_key = mykey` puts the separator in its own whitespace token,
        // so the key above has no inline value to split on. Consume the
        // separator and the value token together so the value never reaches
        // the output. Inline `api_key=sk-…` was already handled above.
        let bare_key = redaction_key(token);
        if is_secret_key(bare_key)
            && tokens
                .peek()
                .is_some_and(|next| *next == "=" || *next == ":")
            && let Some(separator) = tokens.next()
        {
            let value_token = tokens.next();
            // `authorization = Bearer <jwt>` / `authorization = Basic <b64>`:
            // consume the credential as well, otherwise only the marker
            // would be masked and the raw credential would reach the output.
            let value_is_scheme = value_token.is_some_and(is_auth_scheme);
            if value_is_scheme {
                let _ = tokens.next();
            }
            let has_value = value_token.is_some();
            out.push_str(token);
            out.push(' ');
            out.push_str(separator);
            if has_value {
                out.push_str(" [REDACTED]");
            }
            continue;
        }
        // Bare provider keys and AWS access key ids; wrappers around a value
        // must not hide it (`"sk-…"`, `['sk-…']`).
        if is_bare_secret(token) {
            out.push_str("[REDACTED]");
            continue;
        }
        out.push_str(token);
    }
    out
}

// ---- Correlation context --------------------------------------------------

/// Correlation context shared by the stderr drain and the ACP handshake.
///
/// `Clone` shares the same state: the handshake publishes the session id while
/// the stderr drain keeps appending lines.
#[derive(Clone)]
pub(crate) struct DshCorrelation {
    pub(crate) pid: u32,
    pub(crate) session_id: Arc<Mutex<Option<String>>>,
    pub(crate) stderr_lines: Arc<Mutex<VecDeque<String>>>,
    pub(crate) enabled: bool,
}

impl DshCorrelation {
    pub(crate) fn new(pid: u32) -> Self {
        Self {
            pid,
            session_id: Arc::new(Mutex::new(None)),
            stderr_lines: Arc::new(Mutex::new(VecDeque::new())),
            enabled: true,
        }
    }

    /// Offline sink used by the transport tests; it never prints.
    #[cfg(test)]
    pub(crate) fn offline() -> Self {
        Self {
            pid: std::process::id(),
            session_id: Arc::new(Mutex::new(None)),
            stderr_lines: Arc::new(Mutex::new(VecDeque::new())),
            enabled: false,
        }
    }

    pub(crate) fn set_session_id(&self, id: impl Into<String>) {
        *self
            .session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(id.into());
    }

    pub(crate) fn record_stderr_line(&self, mut line: String) {
        if line.len() > MAX_STDERR_LINE_BYTES {
            let mut end = MAX_STDERR_LINE_BYTES;
            while !line.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            line.truncate(end);
            line.push_str("...[truncated]");
        }
        let mut lines = self
            .stderr_lines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if lines.len() >= MAX_STDERR_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// Render captured stderr with the correlation id and secrets masked.
    /// Kept separate from `flush` so tests can assert the exact text.
    pub(crate) fn rendered_lines(&self) -> Vec<String> {
        let session = self
            .session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .unwrap_or_else(|| "-".to_string());
        let lines = self
            .stderr_lines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        lines
            .iter()
            .map(|line| {
                format!(
                    "[dsh pid={} session={}] {}",
                    self.pid,
                    session,
                    redact_secrets(line)
                )
            })
            .collect()
    }
}

pub(crate) const MAX_STDERR_LINE_BYTES: usize = 16 * 1024;
pub(crate) const MAX_STDERR_LINES: usize = 1024;

/// Drain the `dsh` stderr pipe into `correlation` line by line with bounded
/// per-line buffering so an unbounded single line cannot exhaust memory.
///
/// Generic over `AsyncRead` so the drain can be regression-tested with an
/// in-memory duplex stream instead of a real subprocess.
pub(crate) fn spawn_stderr_capture<R>(
    stderr: R,
    correlation: DshCorrelation,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(stderr);
        let mut buf = Vec::new();
        let mut truncated = false;
        loop {
            buf.clear();
            let mut eof = false;
            loop {
                let chunk = match reader.fill_buf().await {
                    Ok([]) => {
                        eof = true;
                        break;
                    }
                    Ok(c) => c,
                    Err(_) => return,
                };
                if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
                    if !truncated {
                        let take = nl.min(MAX_STDERR_LINE_BYTES.saturating_sub(buf.len()));
                        buf.extend_from_slice(&chunk[..take]);
                        if take < nl {
                            truncated = true;
                        }
                    }
                    reader.consume(nl + 1);
                    break;
                }
                if !truncated {
                    let take = chunk
                        .len()
                        .min(MAX_STDERR_LINE_BYTES.saturating_sub(buf.len()));
                    buf.extend_from_slice(&chunk[..take]);
                    if take < chunk.len() {
                        truncated = true;
                    }
                }
                let consumed = chunk.len();
                reader.consume(consumed);
            }
            if eof && buf.is_empty() && !truncated {
                break;
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            let mut line = String::from_utf8_lossy(&buf).into_owned();
            if truncated {
                line.push_str("...[truncated]");
            }
            correlation.record_stderr_line(line);
            truncated = false;
            if eof {
                break;
            }
        }
    })
}

// ---- Patch overlay and child teardown ------------------------------------

/// Validate the optional patch overlay path. An empty value means "unset";
/// a non-empty value must name an existing file, otherwise the typo would
/// silently produce a probe result without the patch (swarm review round 283).
#[allow(dead_code)] // only llm/prompt probes use the patch overlay
pub(crate) fn resolve_patch_path(
    raw: Option<OsString>,
) -> std::result::Result<Option<OsString>, String> {
    match raw {
        None => Ok(None),
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => {
            let path = std::path::Path::new(&value);
            if !path.is_file() {
                Err(format!("DSH_ACP_PATCH is not a file: {value:?}"))
            } else {
                Ok(Some(value))
            }
        }
    }
}

/// CLI args for the spawned `dsh`; an optional `--patch` overlay routes the
/// stage-B probe through the NVIDIA free model without editing global config.
#[allow(dead_code)] // only llm/prompt probes pass --patch
pub(crate) fn dsh_cli_args(patch: Option<&std::ffi::OsStr>) -> Vec<OsString> {
    let mut args = vec![OsString::from("--profile"), OsString::from("acp")];
    if let Some(patch) = patch {
        args.push(OsString::from("--patch"));
        args.push(patch.to_os_string());
    }
    args
}

/// Kill then wait: `wait()` reaps the child so no zombie is left behind.
/// Mirrors `shutdown_child` in `acp_probe` / `acp_multi_turn_probe`.
#[allow(dead_code)] // stream_ui owns a different teardown path
pub(crate) async fn reap_child(child: &mut tokio::process::Child) {
    let _ = child.kill().await;
    let _ = child.wait().await; // reap so no zombie is left behind
}

// ---- Output contract: one routing point for stdout vs stderr --------------

/// Result lines go to stdout; diagnostics go to stderr. `emit` is the single
/// routing point for every ACP binary (previously duplicated in three probes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeStream {
    #[allow(dead_code)] // handshake probes emit result lines; others only emit diagnostics
    Stdout,
    Stderr,
}

thread_local! {
    static OUTPUT_CAPTURE: RefCell<Option<Vec<(ProbeStream, String)>>> =
        const { RefCell::new(None) };
}

pub(crate) fn emit(stream: ProbeStream, line: &str) {
    let captured = OUTPUT_CAPTURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(lines) = slot.as_mut() {
            lines.push((stream, line.to_string()));
            true
        } else {
            false
        }
    });
    if !captured {
        match stream {
            ProbeStream::Stdout => println!("{line}"),
            ProbeStream::Stderr => eprintln!("{line}"),
        }
    }
}

#[cfg(test)]
#[allow(dead_code)] // only probes with stream-capture tests call these
pub(crate) fn start_capture() {
    OUTPUT_CAPTURE.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
}

#[cfg(test)]
#[allow(dead_code)] // only probes with stream-capture tests call these
pub(crate) fn take_capture() -> Vec<(ProbeStream, String)> {
    OUTPUT_CAPTURE.with(|slot| slot.borrow_mut().take().unwrap_or_default())
}

impl DshCorrelation {
    /// Correlation-tagged, redacted stderr lines share one routing point.
    pub(crate) fn flush(&self) {
        if !self.enabled {
            return;
        }
        for line in self.rendered_lines() {
            emit(ProbeStream::Stderr, &line);
        }
    }
}

/// How the graceful shutdown of the `dsh --profile acp` subprocess ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // only the two handshake probes use graceful shutdown
pub(crate) enum ShutdownOutcome {
    /// The agent exited on its own after the ACP transport was closed (EOF).
    Exited,
    /// The agent ignored EOF and was killed after the grace period elapsed.
    KilledAfterTimeout,
    /// `wait()` itself failed, so the child state is unknown.
    WaitFailed,
}

/// Close stdin, allow a bounded grace period for a clean exit, then kill+wait
/// so no zombie survives. `session/close` is unstable in the pinned ACP
/// version, so EOF on stdin is the stable wire-compatible teardown signal.
#[allow(dead_code)] // only the two handshake probes use graceful shutdown
pub(crate) async fn shutdown_child(
    child: &mut tokio::process::Child,
    grace: Duration,
) -> ShutdownOutcome {
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(_status)) => ShutdownOutcome::Exited,
        Ok(Err(error)) => {
            emit(
                ProbeStream::Stderr,
                &format!("child wait failed: {}", redact_secrets(&error.to_string())),
            );
            ShutdownOutcome::WaitFailed
        }
        Err(_elapsed) => {
            emit(
                ProbeStream::Stderr,
                &format!("child did not exit within {grace:?}; killing"),
            );
            let _ = child.kill().await;
            let _ = child.wait().await; // reap so no zombie is left behind
            ShutdownOutcome::KilledAfterTimeout
        }
    }
}

// ---- Prompt resolution ----------------------------------------------------

#[allow(dead_code)] // only the three prompt-driven binaries read this env
pub(crate) const PROMPT_ENV: &str = "DSH_ACP_PROMPT";
#[allow(dead_code)] // only the three prompt-driven binaries cap input length
pub(crate) const MAX_PROMPT_CHARS: usize = 4096;

/// Join every CLI argument with one space and reject blank / control / overlong
/// input. Pure so the boundary contract can be tested without a subprocess.
#[allow(dead_code)] // only the three prompt-driven binaries sanitize CLI/env input
pub(crate) fn sanitize_prompt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c == '\0' || (c.is_control() && !matches!(c, '\n' | '\t')))
    {
        return None;
    }
    if trimmed.chars().count() > MAX_PROMPT_CHARS {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Resolve CLI → environment → the caller-supplied default. Each probe keeps
/// its own `DEFAULT_PROMPT` and a two-argument local wrapper so existing tests
/// and CLI behaviour stay unchanged.
#[allow(dead_code)] // only the three prompt-driven binaries resolve prompts
pub(crate) fn resolve_prompt_with_default(
    args: &[String],
    env_prompt: Option<&str>,
    default: &str,
) -> String {
    let from_args = args.join(" ");
    if let Some(prompt) = sanitize_prompt(&from_args) {
        return prompt;
    }
    env_prompt
        .and_then(sanitize_prompt)
        .unwrap_or_else(|| default.to_owned())
}

// ---- Child environment hardening -----------------------------------------

/// Remove Node-specific injection vectors from the `dsh` child environment.
///
/// `dsh` is launched through a `#!/usr/bin/env node` shim, so a poisoned
/// `NODE_OPTIONS` / `NODE_PATH` in the ambient environment can execute code
/// before any PATH hardening takes effect. Provider credentials remain in the
/// environment — clearing it wholesale would break real model calls.
pub(crate) fn scrub_child_env(cmd: &mut tokio::process::Command) {
    cmd.env_remove("NODE_OPTIONS");
    cmd.env_remove("NODE_PATH");
    cmd.env_remove("LD_PRELOAD");
    cmd.env_remove("LD_LIBRARY_PATH");
    cmd.env_remove("LD_AUDIT");
    cmd.env_remove("DYLD_INSERT_LIBRARIES");
    cmd.env_remove("DYLD_LIBRARY_PATH");
    cmd.env_remove("DYLD_FRAMEWORK_PATH");
}

#[cfg(test)]
mod tests {
    use super::{redact_secrets, resolve_dsh_from, scrub_child_env, trusted_dsh_dirs};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    /// Keys whose value is a separate whitespace token must not leak. Pure:
    /// the shared module is `include`d by six binaries, so no subprocess here.
    #[test]
    fn redaction_masks_separate_token_values() {
        assert_eq!(redact_secrets("password: hunter2"), "password:[REDACTED]");
        assert_eq!(redact_secrets("api_key = mykey"), "api_key = [REDACTED]");
        assert_eq!(redact_secrets("token: abc123"), "token:[REDACTED]");
    }

    /// Only the value token is consumed; neighbours on either side survive.
    #[test]
    fn redaction_consumes_only_the_following_value_token() {
        assert_eq!(
            redact_secrets("prefix password: hunter2 suffix"),
            "prefix password:[REDACTED] suffix"
        );
        assert_eq!(
            redact_secrets("api_key = mykey ordinary"),
            "api_key = [REDACTED] ordinary"
        );
        // A trailing key with no value is a safe boundary, not a panic/leak.
        assert_eq!(redact_secrets("password:"), "password:[REDACTED]");
    }

    /// Previously contracted shapes stay byte-identical: inline values keep
    /// their separator, and `Bearer` still masks the token after the marker.
    #[test]
    fn redaction_masks_later_query_params() {
        assert_eq!(
            redact_secrets("GET https://host/path?foo=1&api_key=SECRET&mode=sync done"),
            "GET https://host/path?foo=1&api_key=[REDACTED]&mode=sync done"
        );
        assert_eq!(
            redact_secrets("client_secret=hunter2"),
            "client_secret=[REDACTED]"
        );
    }

    /// Env-var style names are namespaced (`DEEPSEEK_API_KEY`), so exact-key
    /// matching alone leaked them whenever the value had no known provider
    /// prefix (`abc123` is not `sk-…`).
    #[test]
    fn redaction_masks_namespaced_credential_keys() {
        assert_eq!(
            redact_secrets("DEEPSEEK_API_KEY=abc123"),
            "DEEPSEEK_API_KEY=[REDACTED]"
        );
        assert_eq!(
            redact_secrets("DEEPSEEK_API_KEY = abc123"),
            "DEEPSEEK_API_KEY = [REDACTED]"
        );
        assert_eq!(
            redact_secrets("OPENAI_API_KEY: abc123"),
            "OPENAI_API_KEY:[REDACTED]"
        );
        assert_eq!(
            redact_secrets("GET https://host/path?OK=1&DEEPSEEK_API_KEY=abc123"),
            "GET https://host/path?OK=1&DEEPSEEK_API_KEY=[REDACTED]"
        );
        let json = redact_secrets(r#"{"GITHUB_TOKEN":"abc123"}"#);
        assert!(!json.contains("abc123"), "{json}");
        assert!(json.contains("[REDACTED]"), "{json}");
        for (line, secret) in [
            ("AWS_SECRET_ACCESS_KEY=abc123", "abc123"),
            ("SLACK_BOT_TOKEN=abc123", "abc123"),
            ("STRIPE_SECRET_KEY=abc123", "abc123"),
            ("DB_PASSWORD=hunter2", "hunter2"),
            ("PASSWORD_FILE=/tmp/pw", "/tmp/pw"),
        ] {
            let masked = redact_secrets(line);
            assert!(!masked.contains(secret), "{line} -> {masked}");
            assert!(masked.contains("[REDACTED]"), "{line} -> {masked}");
        }
    }

    /// The namespaced-key rules stop at credential words: ordinary keys that
    /// merely contain `key` or `token` as a fragment stay readable.
    #[test]
    fn redaction_keeps_non_secret_namespaced_keys() {
        for line in [
            "MAX_TOKENS=2048",
            "context_window=128000",
            "tokenizer=cl100k_base",
            "monkey=banana",
            "public_key=abc123",
            "model=deepseek-chat",
        ] {
            assert_eq!(redact_secrets(line), line);
        }
    }

    #[test]
    fn redaction_keeps_inline_and_bearer_contracts() {
        assert_eq!(
            redact_secrets("api_key=sk-secret-value ordinary"),
            "api_key=[REDACTED] ordinary"
        );
        assert_eq!(
            redact_secrets("Authorization: Bearer sk-abc123"),
            "Authorization:[REDACTED] [REDACTED]"
        );
    }

    /// A `Bearer` value must never leave the following credential in clear
    /// text, regardless of whether the separator is inline or its own token.
    #[test]
    fn redaction_masks_bearer_values_in_separate_token_shapes() {
        for line in [
            "authorization = Bearer eyJhbGciOiJIUzI1NiJ9",
            "password : Bearer sk-leaked-jwt",
            "api_key=Bearer sk-leaked-jwt",
        ] {
            let masked = redact_secrets(line);
            assert!(!masked.contains("eyJhbGciOiJIUzI1NiJ9"), "{masked}");
            assert!(!masked.contains("sk-leaked-jwt"), "{masked}");
            assert!(masked.contains("[REDACTED]"), "{masked}");
        }
    }

    #[test]
    fn redaction_masks_basic_values_in_separate_token_shapes() {
        assert_eq!(
            redact_secrets("Authorization: Basic dXNlcjpwYXNz"),
            "Authorization:[REDACTED] [REDACTED]"
        );
        for line in [
            "authorization = Basic dXNlcjpwYXNz",
            "Authorization=Basic dXNlcjpwYXNz",
            "Basic dXNlcjpwYXNz",
        ] {
            let masked = redact_secrets(line);
            assert!(!masked.contains("dXNlcjpwYXNz"), "{masked}");
            assert!(masked.contains("[REDACTED]"), "{masked}");
        }
        // Inline Bearer with a non-`sk-` credential must not leak either.
        let masked = redact_secrets("api_key=Bearer eyJhbGciOiJIUzI1NiJ9");
        assert!(!masked.contains("eyJhbGciOiJIUzI1NiJ9"), "{masked}");
    }

    #[test]
    fn redaction_masks_url_fragments_semicolons_colon_urls_and_provider_keys() {
        assert_eq!(
            redact_secrets("https://host/cb#access_token=SECRET&state=ok"),
            "https://host/cb#access_token=[REDACTED]&state=ok"
        );
        assert_eq!(
            redact_secrets("https://host/path?ok=1#token=SECRET"),
            "https://host/path?ok=1#token=[REDACTED]"
        );
        assert_eq!(
            redact_secrets("https://host/path;session_token=SECRET"),
            "https://host/path;session_token=[REDACTED]"
        );
        assert_eq!(
            redact_secrets(concat!("url:https://alice:hun", "ter2@proxy.internal/v1")),
            "url:https://[REDACTED]@proxy.internal/v1"
        );
        for bare_key in [
            "nvapi-example-token-value",
            "github_pat_11ABCDEF0123456789",
            "ghu_exampleToken123",
            "ghs_exampleToken123",
            "ghr_exampleToken123",
        ] {
            assert_eq!(redact_secrets(bare_key), "[REDACTED]");
        }
    }

    #[test]
    fn scrub_child_env_drops_node_injection_but_keeps_credentials() {
        let mut cmd = tokio::process::Command::new("dsh");
        cmd.env("NODE_OPTIONS", "--require /tmp/payload.js")
            .env("NODE_PATH", "/tmp/modules")
            .env("LD_PRELOAD", "/tmp/evil.so")
            .env("LD_LIBRARY_PATH", "/tmp/lib")
            .env("LD_AUDIT", "/tmp/audit.so")
            .env("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib")
            .env("DYLD_LIBRARY_PATH", "/tmp/dylib")
            .env("DYLD_FRAMEWORK_PATH", "/tmp/fw")
            .env("DEEPSEEK_API_KEY", "placeholder-not-a-real-key");
        scrub_child_env(&mut cmd);
        // `env_remove` records the key with a `None` value; assert that exact
        // state, because a missing entry would inherit the parent's value at
        // spawn time (the regression this helper exists to prevent).
        let value = |name: &str| {
            cmd.as_std()
                .get_envs()
                .find(|(key, _)| key.to_str() == Some(name))
                .and_then(|(_, value)| value)
        };
        let removed = |name: &str| {
            cmd.as_std()
                .get_envs()
                .any(|(key, value)| key.to_str() == Some(name) && value.is_none())
        };
        for name in [
            "NODE_OPTIONS",
            "NODE_PATH",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "LD_AUDIT",
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
            "DYLD_FRAMEWORK_PATH",
        ] {
            assert!(removed(name), "{name} must be removed");
        }
        assert_eq!(
            value("DEEPSEEK_API_KEY"),
            Some(OsStr::new("placeholder-not-a-real-key"))
        );
    }

    #[test]
    fn trusted_dsh_dirs_ignores_relative_and_empty_home() {
        let dirs = trusted_dsh_dirs(Some(Path::new("relative/home")));
        assert!(dirs.iter().all(|dir| dir.is_absolute()));
        assert!(
            !dirs
                .iter()
                .any(|dir| dir.to_string_lossy().contains("relative/home"))
        );
        let dirs = trusted_dsh_dirs(Some(Path::new("")));
        assert!(dirs.iter().all(|dir| dir.is_absolute()));
        let dirs = trusted_dsh_dirs(None);
        assert!(dirs.iter().all(|dir| dir.is_absolute()));
        assert!(!dirs.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_dsh_from_skips_non_executable_file() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("acp-launch-exec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        // Non-executable file must be skipped (and report missing when it is
        // the only candidate).
        let nonexec = dir.join("dsh");
        fs::write(&nonexec, "#!/bin/sh\nexit 0\n").expect("write nonexec");
        let mut perms = fs::metadata(&nonexec).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&nonexec, perms).unwrap();
        let res = resolve_dsh_from(Some(&nonexec), &PathBuf::from("/"), &[]);
        assert!(res.is_err(), "non-executable file must be skipped");

        // Executable file resolves.
        let exec = dir.join("dsh-exec");
        fs::write(&exec, "#!/bin/sh\nexit 0\n").expect("write exec");
        let mut perms = fs::metadata(&exec).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exec, perms).unwrap();
        let resolved =
            resolve_dsh_from(Some(&exec), &PathBuf::from("/"), &[]).expect("resolve exec");
        assert_eq!(resolved, exec);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redaction_masks_url_userinfo_and_query_secrets() {
        assert_eq!(
            redact_secrets("proxy=https://alice:hunter2@proxy.internal:8080/v1?api_key=SECRET"),
            "proxy=https://[REDACTED]@proxy.internal:8080/v1?api_key=[REDACTED]"
        );
        assert_eq!(
            redact_secrets("GET https://token-only@example.com/resource"),
            "GET https://[REDACTED]@example.com/resource"
        );
        assert_eq!(
            redact_secrets("GET https://example.com/resource"),
            "GET https://example.com/resource"
        );
    }

    #[tokio::test]
    async fn stderr_capture_bounds_line_length_and_line_count() {
        use tokio::io::AsyncWriteExt;

        let corr = super::DshCorrelation::offline();
        let (mut writer, reader) = tokio::io::duplex(64 * 1024);
        let handle = super::spawn_stderr_capture(reader, corr.clone());

        let oversized_line = format!("{}\n", "x".repeat(super::MAX_STDERR_LINE_BYTES + 512));
        writer
            .write_all(oversized_line.as_bytes())
            .await
            .expect("write oversized line");
        for i in 0..(super::MAX_STDERR_LINES + 10) {
            writer
                .write_all(format!("line-{i}\n").as_bytes())
                .await
                .expect("write line");
        }
        drop(writer);
        handle.await.expect("stderr capture join");

        let lines = corr.stderr_lines.lock().expect("lock");
        assert_eq!(lines.len(), super::MAX_STDERR_LINES);
        assert_eq!(lines.back().map(String::as_str), Some("line-1033"));
        drop(lines);

        let single = super::DshCorrelation::offline();
        single.record_stderr_line("a".repeat(super::MAX_STDERR_LINE_BYTES + 100));
        let recorded = single.stderr_lines.lock().expect("lock");
        assert!(recorded[0].ends_with("...[truncated]"));
        assert!(recorded[0].len() <= super::MAX_STDERR_LINE_BYTES + "...[truncated]".len());
    }

    #[tokio::test]
    async fn stderr_capture_strips_crlf_carriage_return() {
        use tokio::io::AsyncWriteExt;

        let corr = super::DshCorrelation::offline();
        let (mut writer, reader) = tokio::io::duplex(4096);
        let handle = super::spawn_stderr_capture(reader, corr.clone());

        writer
            .write_all(b"first line\r\nsecond line\r\n")
            .await
            .expect("write crlf lines");
        drop(writer);
        handle.await.expect("stderr capture join");

        let lines: Vec<String> = corr
            .stderr_lines
            .lock()
            .expect("lock")
            .iter()
            .cloned()
            .collect();
        assert_eq!(lines, vec!["first line", "second line"]);
    }

    #[test]
    fn redaction_masks_compact_and_nested_json_secrets() {
        let compact = redact_secrets(r#"{"user":"alice","api_key":"secret-val-1","mode":"fast"}"#);
        assert!(!compact.contains("secret-val-1"), "{compact}");
        assert!(compact.contains("\"user\":\"alice\""), "{compact}");
        assert!(compact.contains("\"mode\":\"fast\""), "{compact}");
        assert!(compact.contains("[REDACTED]"), "{compact}");

        let nested_bearer = redact_secrets(
            r#"{"headers":{"Authorization":"Bearer eyJhbGciOiJIUzI1NiJ9.payload"}}"#,
        );
        assert!(
            !nested_bearer.contains("eyJhbGciOiJIUzI1NiJ9"),
            "{nested_bearer}"
        );
        assert!(nested_bearer.contains("[REDACTED]"), "{nested_bearer}");

        let spaced_json =
            redact_secrets(r#"{"user":"alice","api_key": "secret-after-space","ok":true}"#);
        assert!(!spaced_json.contains("secret-after-space"), "{spaced_json}");
        assert!(spaced_json.contains("[REDACTED]"), "{spaced_json}");

        let spaced_bearer =
            redact_secrets(r#"{"user":"alice","Authorization": "Bearer eyJhbGciOiJIUzI1NiJ9"}"#);
        assert!(
            !spaced_bearer.contains("eyJhbGciOiJIUzI1NiJ9"),
            "{spaced_bearer}"
        );
        assert!(spaced_bearer.contains("[REDACTED]"), "{spaced_bearer}");

        let pretty_bearer = redact_secrets(r#""Authorization": "Bearer eyJhbGciOiJIUzI1NiJ9""#);
        assert!(
            !pretty_bearer.contains("eyJhbGciOiJIUzI1NiJ9"),
            "{pretty_bearer}"
        );
        assert!(pretty_bearer.contains("[REDACTED]"), "{pretty_bearer}");

        let pretty_basic = redact_secrets(r#""Authorization": "Basic dXNlcjpwYXNz""#);
        assert!(!pretty_basic.contains("dXNlcjpwYXNz"), "{pretty_basic}");
        assert!(pretty_basic.contains("[REDACTED]"), "{pretty_basic}");
    }

    #[test]
    fn redaction_masks_comma_lists_arrays_query_mix_and_value_provider_keys() {
        let comma_kv = redact_secrets("foo=1,api_key=SECRET123,bar=2");
        assert_eq!(comma_kv, "foo=1,api_key=[REDACTED],bar=2");

        let json_secret_with_amp = redact_secrets(r#"{"secret":"a=b&c=d","ok":1}"#);
        assert!(
            !json_secret_with_amp.contains("a=b"),
            "{json_secret_with_amp}"
        );
        assert!(
            !json_secret_with_amp.contains("c=d"),
            "{json_secret_with_amp}"
        );
        assert!(
            json_secret_with_amp.contains("\"ok\":1"),
            "{json_secret_with_amp}"
        );

        let json_url_and_pw = redact_secrets(
            r#"{"url":"https://u1:p1@proxy.example/v1?api_key=SECRET&mode=sync","password":"pw1"}"#,
        );
        assert!(!json_url_and_pw.contains("u1:p1"), "{json_url_and_pw}");
        assert!(!json_url_and_pw.contains("SECRET"), "{json_url_and_pw}");
        assert!(!json_url_and_pw.contains("pw1"), "{json_url_and_pw}");
        assert!(json_url_and_pw.contains("mode=sync"), "{json_url_and_pw}");

        let multi_url =
            redact_secrets(r#"{"a":"https://u1:p1@h1.example/","b":"https://u2:p2@h2.example/"}"#);
        assert!(!multi_url.contains("u1:p1"), "{multi_url}");
        assert!(!multi_url.contains("u2:p2"), "{multi_url}");

        let array_bare =
            redact_secrets(r#"{"items":["ok","sk-example-secret","nvapi-example-secret"]}"#);
        assert!(!array_bare.contains("sk-example-secret"), "{array_bare}");
        assert!(!array_bare.contains("nvapi-example-secret"), "{array_bare}");
        assert!(array_bare.contains("\"ok\""), "{array_bare}");

        let arbitrary_key = redact_secrets(r#"{"x":"sk-example-secret"} foo=nvapi-example-val"#);
        assert!(
            !arbitrary_key.contains("sk-example-secret"),
            "{arbitrary_key}"
        );
        assert!(
            !arbitrary_key.contains("nvapi-example-val"),
            "{arbitrary_key}"
        );
    }
}
