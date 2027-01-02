//! Runtime configuration, read once from the environment (and `.env`).
use crate::auth::{AuthConfig, SessionCookies};
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};
use zeroize::Zeroizing;

/// Where mentions are posted, and whose.
#[derive(Clone)]
pub struct WatchConfig {
    pub url: String,
    pub token: Option<Zeroizing<String>>,
    pub allow: Vec<String>,
    pub interval: Duration,
    pub seen_file: PathBuf,
}

/// The URL can carry a credential and the token is one: neither is ever printed.
impl std::fmt::Debug for WatchConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchConfig")
            .field("allow", &self.allow)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct Config {
    /// None unless X_WATCH_URL is set.
    pub watch: Option<WatchConfig>,
    pub http: HttpConfig,
    pub browser: BrowserConfig,
    pub auth: AuthConfig,
    /// `None` unless `DB_ENABLED=true`: the server runs without a database by default.
    pub db: Option<DbConfig>,
    /// Translate tweets to French through Google Translate. X_TRANSLATE, default true.
    pub translate: bool,
    pub log_dir: PathBuf,
    /// LOG_LEVEL, default `info`: a level, or a full `tracing` filter.
    pub log_level: String,
    /// Extra log files. LOG_FILES, comma-separated.
    pub log_files: Vec<PathBuf>,
    /// Tool names blocked server-side. X_DENY_TOOLS, comma-separated.
    pub deny_tools: BTreeSet<String>,
}

#[derive(Clone)]
pub struct HttpConfig {
    pub host: String,
    pub port: u16,
    /// Always `/mcp`, the only path litemcp serves.
    pub endpoint: String,
    /// Token required from HTTP clients. MCP_BEARER_TOKEN.
    pub bearer_token: Option<Zeroizing<String>>,
}

#[derive(Clone)]
pub struct BrowserConfig {
    pub obscura_path: PathBuf,
    pub proxy: Option<String>,
    pub max_pages: usize,
    /// The browser is stopped after this long without a page; zero: never.
    /// X_BROWSER_IDLE_TIMEOUT_SECS, default 300.
    pub idle_timeout: Duration,
    /// Resident memory above which the browser is recycled, open pages being spared until twice
    /// that; 0: no limit. X_BROWSER_MAX_MEMORY_MB, default 1024.
    pub max_memory_mb: u64,
    /// Where screenshots of failed posts are written.
    pub failure_dir: PathBuf,
    /// Tests only: permit loopback pages.
    pub allow_private_network: bool,
}

#[derive(Clone)]
pub struct DbConfig {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
}

impl Config {
    /// Reads the first `.env` found in the current directory, then in the executable's directory
    /// and its parents. Real environment variables win over the file, even when empty.
    pub fn from_env() -> Result<Self> {
        let cwd = std::env::current_dir().context("current directory")?;
        let exe = std::env::current_exe().unwrap_or_default();
        let root = std::iter::once(cwd.as_path())
            .chain(exe.ancestors().skip(1))
            .find(|dir| dir.join(".env").is_file());

        let mut vars = match root {
            Some(dir) => {
                let path = dir.join(".env");
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                parse_dotenv(&text)
            }
            None => HashMap::new(),
        };
        vars.extend(
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
        );
        Self::from_vars(&vars, root.unwrap_or(&cwd))
    }

    /// Builds the configuration from `vars`; relative paths resolve from `root`.
    pub fn from_vars(vars: &HashMap<String, String>, root: &Path) -> Result<Self> {
        let vars = Vars(vars);
        let path = |name, default| root.join(vars.get(name).unwrap_or(default));

        let endpoint = vars.string("FASTMCP_ENDPOINT", "/mcp");
        if endpoint != "/mcp" {
            bail!("FASTMCP_ENDPOINT must be /mcp, the only path this server supports");
        }
        let max_pages = vars.number("X_MAX_PAGES", 3)?;
        if max_pages == 0 {
            bail!("X_MAX_PAGES must be at least 1");
        }
        let max_memory_mb = vars.number("X_BROWSER_MAX_MEMORY_MB", 1024)?;
        if (1..128).contains(&max_memory_mb) {
            bail!("X_BROWSER_MAX_MEMORY_MB must be 0 (no limit) or at least 128");
        }
        let login_timeout = vars.number("X_LOGIN_TIMEOUT_SECS", 600)?;
        if login_timeout == 0 {
            bail!("X_LOGIN_TIMEOUT_SECS must be at least 1");
        }
        let secret = |name| vars.get(name).map(|value| Zeroizing::new(value.to_owned()));
        let env_cookies = match (secret("X_AUTH_TOKEN"), secret("X_CT0")) {
            (Some(auth_token), Some(ct0)) => Some(SessionCookies { auth_token, ct0 }),
            (None, None) => None,
            (Some(_), None) => bail!("X_CT0 is missing: X_AUTH_TOKEN needs both cookies"),
            (None, Some(_)) => bail!("X_AUTH_TOKEN is missing: X_CT0 needs both cookies"),
        };
        let obscura_path = match vars.get("OBSCURA_PATH") {
            Some(path) => root.join(path),
            // The official release, downloaded on first use (`browser::download`).
            None => crate::browser::download::managed_path(root),
        };
        let db = if vars.bool("DB_ENABLED", false)? {
            let password = vars
                .raw("DB_PASSWORD")
                .context("DB_PASSWORD is missing: DB_ENABLED=true requires DB_PASSWORD")?;
            Some(DbConfig {
                host: vars.string("DB_HOST", "localhost"),
                port: vars.number("DB_PORT", 5432)?,
                database: vars.string("DB_NAME", "financial_analyst"),
                user: vars.string("DB_USER", "postgres"),
                password: password.to_owned(),
            })
        } else {
            None
        };

        let watch = match vars.get("X_WATCH_URL") {
            Some(url) => {
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    bail!("X_WATCH_URL must be an http or https URL");
                }
                let allow: Vec<String> = vars
                    .get("X_WATCH_ALLOW")
                    .unwrap_or_default()
                    .split(',')
                    .map(|a| a.trim().to_owned())
                    .filter(|a| !a.is_empty())
                    .collect();
                if allow.is_empty() {
                    bail!("X_WATCH_ALLOW is missing: list who may wake the agent (\"*\": anyone)");
                }
                let interval = vars.number("X_WATCH_INTERVAL_SECS", 300)?;
                if interval < 60 {
                    bail!("X_WATCH_INTERVAL_SECS must be at least 60");
                }
                Some(WatchConfig {
                    url: url.to_owned(),
                    token: secret("X_WATCH_TOKEN"),
                    allow,
                    interval: Duration::from_secs(interval),
                    seen_file: root.join("watch_seen.json"),
                })
            }
            None => None,
        };

        Ok(Self {
            watch,
            http: HttpConfig {
                host: vars.string("FASTMCP_HOST", "localhost"),
                port: vars.number("FASTMCP_PORT", 3142)?,
                endpoint,
                bearer_token: secret("MCP_BEARER_TOKEN"),
            },
            browser: BrowserConfig {
                obscura_path,
                proxy: vars.get("OBSCURA_PROXY").map(str::to_owned),
                max_pages,
                idle_timeout: Duration::from_secs(vars.number("X_BROWSER_IDLE_TIMEOUT_SECS", 300)?),
                max_memory_mb,
                failure_dir: root.join("failures"),
                allow_private_network: false,
            },
            auth: AuthConfig {
                session_file: path("X_SESSION_FILE", "session.dat"),
                login_browser: vars
                    .get("X_LOGIN_BROWSER")
                    .map(|browser| root.join(browser)),
                login_url: "https://x.com/i/flow/login".into(),
                auto_login: vars.bool("X_AUTO_LOGIN", true)?,
                login_timeout: Duration::from_secs(login_timeout),
                env_cookies,
            },
            db,
            translate: vars.bool("X_TRANSLATE", true)?,
            log_dir: path("LOG_DIR", "logs"),
            log_level: vars.string("LOG_LEVEL", "info"),
            log_files: vars
                .get("LOG_FILES")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|file| !file.is_empty())
                .map(|file| root.join(file))
                .collect(),
            deny_tools: vars
                .get("X_DENY_TOOLS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }
}

/// Variable lookups where a blank value counts as unset. Errors never quote the value.
struct Vars<'a>(&'a HashMap<String, String>);

impl<'a> Vars<'a> {
    fn raw(&self, name: &str) -> Option<&'a str> {
        self.0
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty())
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.raw(name).map(str::trim)
    }

    fn string(&self, name: &str, default: &str) -> String {
        self.get(name).unwrap_or(default).to_owned()
    }

    fn number<T: FromStr>(&self, name: &str, default: T) -> Result<T> {
        let Some(value) = self.get(name) else {
            return Ok(default);
        };
        value
            .parse()
            .ok()
            .with_context(|| format!("{name} is not a valid number"))
    }

    fn bool(&self, name: &str, default: bool) -> Result<bool> {
        match self.get(name).map(str::to_ascii_lowercase).as_deref() {
            None => Ok(default),
            Some("true" | "1" | "yes" | "on") => Ok(true),
            Some("false" | "0" | "no" | "off") => Ok(false),
            Some(_) => bail!("{name} must be true or false"),
        }
    }
}

/// Same grammar as Node's `dotenv`, so existing files keep working. The `dotenvy` crate expands `$`
/// and rejects backslashes, which corrupts passwords and Windows paths.
pub fn parse_dotenv(text: &str) -> HashMap<String, String> {
    let line = Regex::new(
        r#"(?m)^\s*(?:export\s+)?([\w.-]+)(?:\s*=\s*?|:\s+?)(\s*'(?:\\'|[^'])*'|\s*"(?:\\"|[^"])*"|\s*`(?:\\`|[^`])*`|[^#\r\n]+)?\s*(?:#.*)?$"#,
    )
    .expect("valid regex");
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    line.captures_iter(&text)
        .map(|captures| {
            let value = captures.get(2).map_or("", |m| m.as_str().trim());
            let unquoted = |quote| value.strip_prefix(quote)?.strip_suffix(quote);
            let value = if let Some(inner) = unquoted('"') {
                inner.replace("\\n", "\n").replace("\\r", "\r")
            } else {
                unquoted('\'')
                    .or_else(|| unquoted('`'))
                    .unwrap_or(value)
                    .to_owned()
            };
            (captures[1].to_owned(), value)
        })
        .collect()
}
