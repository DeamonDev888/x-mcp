//! What can be told about Obscura: its build, and the JavaScript errors it printed.
//!
//! Obscura prints page errors on its own output. They are kept and logged here, without URL
//! parameters or anything that could be a token.
use super::{command, lock};
use regex::{Captures, Regex};
use serde::Serialize;
use std::{
    collections::{BTreeSet, VecDeque},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime},
};

/// What `compat.js` adds to the pages when Obscura lacks it.
const COMPAT_APIS: [&str; 3] = [
    "PerformanceResourceTiming",
    "PerformanceNavigationTiming",
    "Element.prototype.animate",
];
/// Only compiled into an Obscura built with its `stealth` feature (docs/STEALTH.md).
const FULL_STEALTH: &[u8] = b"TLS fingerprint impersonation + tracker blocking";
const BLOCKING_ONLY: &[u8] = b"Stealth mode enabled (tracker blocking)";

const MAX_CHARS: usize = 300;
const KEPT_ERRORS: usize = 20;
const KEPT_APIS: usize = 30;
/// The same error is logged at most once in this time.
const REPEAT_AFTER: Duration = Duration::from_secs(60);
/// And no more than this many errors in that time, whatever they say.
const BURST: usize = 20;
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

macro_rules! regexes {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| regex($pattern));)*
    };
}

regexes! {
    ANSI = r"\x1b\[[0-9;?]*[A-Za-z]";
    // The first line of a record; stack lines have no header and are skipped.
    HEADER = r"^\d{4}-\d\d-\d\dT\S+\s+(ERROR|WARN)\s+([\w:]+):\s(.*)$";
    DATA_URL = r"data:[^\s,]*,\S*";
    URL = r#"((?:https?|wss?|blob|file)://)(?:[^\s/"'@?#]*@)?([^\s?#]*)(?:[?#]\S*)?"#;
    QUERY = r"\?[\w\[\]%.-]+=\S*";
    BEARER = r"(?i)\b(bearer|basic)\s+[^\s,;]+";
    SECRET = r#"(?i)([\w-]*(?:token|ct0|cookie|authorization|password|secret|csrf|session|guest_id|twid|kdt|api_?key)[\w-]*["']?\s*[:=]\s*)("[^"]*"|'[^']*'|[^\s;,&}\]]+)"#;
    EMAIL = r"[\w.+-]+@[\w-]+\.[\w.-]+";
    OPAQUE = r"[A-Za-z0-9_+=%-]{16,}";
    MISSING = r#"([^\s:'"]+) is not (?:defined|a function|a constructor)"#;
}

/// The line without colours, URL parameters or values that could be secrets, truncated.
pub(super) fn sanitize(message: &str) -> String {
    let text = ANSI.replace_all(message, "");
    let text: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(4000)
        .collect();
    let text = DATA_URL.replace_all(&text, "data:…");
    let text = URL.replace_all(&text, "$1$2");
    let text = QUERY.replace_all(&text, "?…");
    let text = BEARER.replace_all(&text, "$1 [masqué]");
    let text = SECRET.replace_all(&text, "${1}[masqué]");
    let text = EMAIL.replace_all(&text, "[masqué]");
    let text = OPAQUE.replace_all(&text, |found: &Captures| {
        let run = &found[0];
        if run.len() >= 32 || run.bytes().any(|b| b.is_ascii_digit()) {
            "[masqué]".to_owned()
        } else {
            run.to_owned()
        }
    });
    let mut chars = text.trim().chars();
    let mut short: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

/// The message of an output line of Obscura, if it reports a JavaScript error.
fn js_error(line: &str) -> Option<String> {
    let line = ANSI.replace_all(line, "");
    let found = HEADER.captures(line.trim_end())?;
    let (level, target, message) = (&found[1], &found[2], &found[3]);
    // Errors of the page's own scripts are only warnings for Obscura.
    let lower = message.to_ascii_lowercase();
    let script_failure = target != "obscura::console"
        && lower.contains("error")
        && ["script", "module", "javascript"]
            .iter()
            .any(|word| lower.contains(word));
    if level != "ERROR" && !script_failure {
        return None;
    }
    Some(sanitize(message)).filter(|m| !m.is_empty())
}

#[derive(Debug, Clone, Serialize)]
pub struct JsError {
    pub message: String,
    pub count: u64,
    /// UTC, RFC 3339.
    pub last_seen: String,
    #[serde(skip)]
    logged: Option<Instant>,
}

#[derive(Default)]
struct Seen {
    /// Most recent last.
    errors: VecDeque<JsError>,
    missing: BTreeSet<String>,
    logged: VecDeque<Instant>,
}

/// The errors seen since the server started, across restarts of Obscura.
#[derive(Default)]
pub(super) struct Journal(Mutex<Seen>);

impl Journal {
    /// Takes one output line of Obscura.
    pub(super) fn read(&self, line: &str) {
        if let Some(message) = js_error(line)
            && let Some(count) = self.record(&message, Instant::now())
        {
            tracing::warn!(target: "obscura", count, "erreur JavaScript : {message}");
        }
    }

    /// Returns how often the error was seen, if it is to be logged now.
    fn record(&self, message: &str, now: Instant) -> Option<u64> {
        let mut seen = lock(&self.0);
        for found in MISSING.captures_iter(message) {
            let name = &found[1];
            if seen.missing.len() < KEPT_APIS && !name.contains("masqué") {
                seen.missing.insert(name.to_owned());
            }
        }
        let mut error = match seen.errors.iter().position(|e| e.message == message) {
            Some(index) => seen.errors.remove(index)?,
            None => JsError {
                message: message.to_owned(),
                count: 0,
                last_seen: String::new(),
                logged: None,
            },
        };
        error.count += 1;
        error.last_seen = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        while seen
            .logged
            .front()
            .is_some_and(|at| now.duration_since(*at) >= REPEAT_AFTER)
        {
            seen.logged.pop_front();
        }
        let log = seen.logged.len() < BURST
            && error
                .logged
                .is_none_or(|at| now.duration_since(at) >= REPEAT_AFTER);
        if log {
            error.logged = Some(now);
            seen.logged.push_back(now);
        }
        let count = error.count;
        seen.errors.push_back(error);
        if seen.errors.len() > KEPT_ERRORS {
            seen.errors.pop_front();
        }
        log.then_some(count)
    }
}

/// How the Obscura binary was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StealthBuild {
    /// TLS impersonation and tracker blocking.
    Full,
    TrackerBlockingOnly,
    /// No binary, or one that says neither.
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stealth {
    /// Always: x-mcp has no setting to turn it off.
    pub requested: bool,
    pub build: StealthBuild,
}

/// What can be told without starting the browser.
#[derive(Debug, Serialize)]
pub struct Diagnostics {
    pub obscura_version: Option<String>,
    pub stealth: Stealth,
    /// Added to the pages by x-mcp where Obscura lacks them.
    pub compat_apis: Vec<&'static str>,
    /// Named by « is not defined » or « is not a function » errors.
    pub missing_apis: Vec<String>,
    /// Most recent first.
    pub recent_js_errors: Vec<JsError>,
}

/// Identifies a binary, so that it is only examined again once replaced.
type Stamp = (PathBuf, u64, Option<SystemTime>);

#[derive(Clone)]
struct Binary {
    stamp: Stamp,
    version: Option<String>,
    stealth: StealthBuild,
}

#[derive(Default)]
pub(super) struct Inspector(tokio::sync::Mutex<Option<Binary>>);

impl Inspector {
    pub(super) async fn report(
        &self,
        exe: &Path,
        stealth_requested: bool,
        journal: &Journal,
    ) -> Diagnostics {
        let binary = self.binary(exe).await;
        let seen = lock(&journal.0);
        Diagnostics {
            obscura_version: binary.as_ref().and_then(|b| b.version.clone()),
            stealth: Stealth {
                requested: stealth_requested,
                build: binary.map_or(StealthBuild::Unknown, |b| b.stealth),
            },
            compat_apis: COMPAT_APIS.to_vec(),
            missing_apis: seen.missing.iter().cloned().collect(),
            recent_js_errors: seen.errors.iter().rev().cloned().collect(),
        }
    }

    async fn binary(&self, exe: &Path) -> Option<Binary> {
        let metadata = std::fs::metadata(exe).ok().filter(|m| m.is_file())?;
        let stamp = (exe.to_owned(), metadata.len(), metadata.modified().ok());
        let mut cached = self.0.lock().await;
        if let Some(binary) = cached.as_ref().filter(|b| b.stamp == stamp) {
            return Some(binary.clone());
        }
        let path = exe.to_owned();
        let stealth = tokio::task::spawn_blocking(move || stealth_build(&path))
            .await
            .unwrap_or(StealthBuild::Unknown);
        let binary = Binary {
            stamp,
            version: version(exe).await,
            stealth,
        };
        *cached = Some(binary.clone());
        Some(binary)
    }
}

/// `serve` only says this with `-v`, and would have to be started: the message is looked for in
/// the binary instead.
fn stealth_build(exe: &Path) -> StealthBuild {
    let Ok(bytes) = std::fs::read(exe) else {
        return StealthBuild::Unknown;
    };
    let contains = |needle: &[u8]| {
        bytes
            .windows(needle.len())
            .any(|window| window[0] == needle[0] && window == needle)
    };
    if contains(FULL_STEALTH) {
        StealthBuild::Full
    } else if contains(BLOCKING_ONLY) {
        StealthBuild::TrackerBlockingOnly
    } else {
        StealthBuild::Unknown
    }
}

async fn version(exe: &Path) -> Option<String> {
    let mut command = command(exe);
    command.arg("--version");
    let output = tokio::time::timeout(VERSION_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next()?.trim();
    (output.status.success() && !line.is_empty()).then(|| line.chars().take(80).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "\x1b[2m2026-12-31T05:51:07.397029Z\x1b[0m \x1b[31mERROR\x1b[0m \
        \x1b[2mobscura::console\x1b[0m\x1b[2m:\x1b[0m ";

    #[test]
    fn only_javascript_errors_are_kept() {
        let line = format!("{HEAD}Dynamic inline script error: xmcpThing is not defined\r");
        assert_eq!(
            js_error(&line).unwrap(),
            "Dynamic inline script error: xmcpThing is not defined"
        );
        let page = "2026-12-31T05:51:07Z  WARN obscura_browser::page: Inline script error: JS \
            error: TypeError: {}.foo is not a function";
        assert!(js_error(page).is_some());
        for other in [
            "    at <eval-remote>:5:26",
            "2026-12-31T05:51:07Z  WARN obscura::console: warned",
            "2026-12-31T05:51:07Z  INFO obscura: Stealth mode enabled",
        ] {
            assert_eq!(js_error(other), None, "{other}");
        }
    }

    #[test]
    fn nothing_that_could_be_a_secret_is_kept() {
        let hex = "0123456789abcdef0123456789abcdef01234567";
        for secret in [
            format!("failed https://x.com/i/api/a?variables={{\"q\": \"{hex}\"}}"),
            format!("cookie: auth_token={hex}; ct0={hex}"),
            format!("headers {{\"authorization\":\"Bearer {hex}\",\"x-csrf-token\":\"{hex}\"}}"),
            format!("value {hex} rejected"),
            "GET /path?user=bob@example.com".to_owned(),
            "password='hunter2' for someone@example.com".to_owned(),
            "at https://user:hunter2@host/p#frag=hunter2".to_owned(),
        ] {
            let clean = sanitize(&secret);
            for leak in [&hex[..16], "hunter2", "example.com", "variables"] {
                assert!(!clean.contains(leak), "{clean}");
            }
        }
        assert_eq!(
            sanitize("at https://x.com/home?s=1:2:3"),
            "at https://x.com/home"
        );
        assert_eq!(
            sanitize("ReferenceError: PerformanceNavigationTiming is not defined"),
            "ReferenceError: PerformanceNavigationTiming is not defined"
        );
        assert_eq!(sanitize(&"é ".repeat(400)).chars().count(), MAX_CHARS + 1);
    }

    #[test]
    fn repeats_and_bursts_are_not_logged() {
        let journal = Journal::default();
        let start = Instant::now();
        assert_eq!(journal.record("a.b is not a function", start), Some(1));
        assert_eq!(journal.record("a.b is not a function", start), None);
        assert_eq!(
            journal.record("a.b is not a function", start + REPEAT_AFTER),
            Some(3)
        );
        let later = start + REPEAT_AFTER * 3;
        let logged = (0..50)
            .filter(|n| journal.record(&format!("error {n}"), later).is_some())
            .count();
        assert_eq!(logged, BURST);
        let seen = journal.0.lock().unwrap();
        assert_eq!(seen.errors.len(), KEPT_ERRORS);
        assert!(seen.missing.contains("a.b"));
    }

    #[test]
    fn compat_apis_are_those_of_the_script() {
        for name in COMPAT_APIS {
            assert!(include_str!("compat.js").contains(name), "{name}");
        }
    }
}
