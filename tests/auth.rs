//! Session handling, with a local page in place of X and a headless Chrome or Edge.
use axum::{
    Router,
    http::header::SET_COOKIE,
    response::{AppendHeaders, Html},
    routing::get,
};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, MutexGuard};
use x_mcp::auth::{AuthConfig, AuthError, AuthState, SessionCookies, SessionManager, TestOptions};
use zeroize::Zeroizing;

const TOKEN: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const CT0: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn session(auth_token: &str, ct0: &str) -> SessionCookies {
    SessionCookies {
        auth_token: Zeroizing::new(auth_token.into()),
        ct0: Zeroizing::new(ct0.into()),
    }
}

/// A directory of its own for each test, deleted at the end.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("x-mcp-auth-test-{:032x}", rand::random::<u128>()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("session.dat")
    }

    /// The browser path is wrong, so that no test opens a window by accident.
    fn config(&self) -> AuthConfig {
        AuthConfig {
            session_file: self.file(),
            login_browser: Some(self.0.join("no-browser.exe")),
            login_url: "http://127.0.0.1:9/".into(),
            auto_login: false,
            login_timeout: Duration::from_secs(20),
            env_cookies: None,
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(config: AuthConfig) -> Arc<SessionManager> {
    SessionManager::with_options(
        config,
        TestOptions {
            headless: true,
            ..Default::default()
        },
    )
}

fn refusal(manager: &SessionManager) -> AuthError {
    let error = manager.cookies().err().expect("cookies should be refused");
    error.downcast::<AuthError>().expect("an AuthError")
}

fn holds(manager: &SessionManager, expected: &SessionCookies) -> bool {
    manager.cookies().is_ok_and(|cookies| cookies == *expected)
}

#[test]
fn stores_the_session_encrypted_and_reads_it_back() {
    let dir = Dir::new();
    let manager = open(dir.config());
    assert_eq!(refusal(&manager).state, AuthState::NotConfigured);

    manager
        .import(session(&format!(" {TOKEN}\r\n"), CT0))
        .unwrap();
    manager.report(AuthState::Active, Some("@someone".into()));

    let bytes = fs::read(dir.file()).unwrap();
    #[cfg(windows)]
    for secret in [TOKEN, CT0, "auth_token", "someone"] {
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "plaintext in the file"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(!bytes.is_empty());
        assert_eq!(
            fs::metadata(dir.file()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        fs::read_dir(&dir.0).unwrap().count(),
        1,
        "temporary file left"
    );

    let other = open(dir.config());
    assert!(holds(&other, &session(TOKEN, CT0)));
    let status = other.status();
    assert_eq!(status.state, AuthState::Unverified);
    assert_eq!(
        (status.source, status.handle.as_deref()),
        (Some("session_file"), Some("someone"))
    );
    let shown = format!(
        "{status:?} {}",
        serde_json::to_string(&manager.status()).unwrap()
    );
    assert!(!shown.contains(TOKEN) && !shown.contains(CT0));
}

#[test]
fn rejects_malformed_cookies_without_repeating_them() {
    let dir = Dir::new();
    let manager = open(dir.config());
    for bad in ["", "secret; Path=/", "secret\nvalue"] {
        let message = manager.import(session(bad, CT0)).unwrap_err().to_string();
        assert!(message.contains("auth_token") && !message.contains("secret"));
    }
    assert!(!dir.file().exists());
}

#[test]
fn reports_an_unreadable_file_and_keeps_it() {
    let dir = Dir::new();
    let manager = open(dir.config());
    manager.import(session(TOKEN, CT0)).unwrap();
    let mut bytes = fs::read(dir.file()).unwrap();
    let middle = bytes.len() / 2;
    bytes.truncate(middle);
    fs::write(dir.file(), &bytes).unwrap();

    let fresh = open(AuthConfig {
        env_cookies: Some(session("env", "env")),
        ..dir.config()
    });
    for manager in [&manager, &fresh] {
        let error = refusal(manager);
        assert_eq!(error.state, AuthState::NotConfigured);
        assert!(error.message.contains("illisible"), "{error}");
        assert_eq!(manager.status().hint, Some(error.message));
    }
    assert_eq!(fs::read(dir.file()).unwrap(), bytes);

    fresh.import(session(TOKEN, CT0)).unwrap();
    assert!(holds(&fresh, &session(TOKEN, CT0)) && holds(&manager, &session(TOKEN, CT0)));
}

#[test]
fn blocked_sessions_fail_fast_until_replaced() {
    for state in [AuthState::Expired, AuthState::Locked, AuthState::Suspended] {
        let dir = Dir::new();
        let manager = open(dir.config());
        manager.import(session(TOKEN, CT0)).unwrap();
        manager.report(AuthState::Active, None);
        assert_eq!(manager.status().state, AuthState::Active);
        assert!(manager.status().last_checked.is_some() && manager.status().hint.is_none());

        manager.report(state, None);
        assert_eq!(refusal(&manager).state, state);
        manager.report(AuthState::Active, None);
        assert_eq!(
            refusal(&manager).state,
            state,
            "a late success must not revive the session"
        );

        // As `x-mcp login` does in another process.
        open(dir.config()).import(session("newer", CT0)).unwrap();
        assert!(holds(&manager, &session("newer", CT0)));
        assert_eq!(manager.status().state, AuthState::Unverified);
    }
}

#[test]
fn reload_tells_whether_the_cookies_changed() {
    let dir = Dir::new();
    let (first, second) = (open(dir.config()), open(dir.config()));
    assert!(!second.reload());
    first.import(session(TOKEN, CT0)).unwrap();
    assert!(second.reload());
    assert!(!second.reload());
    first.import(session(TOKEN, CT0)).unwrap();
    assert!(!second.reload(), "same cookies written again");
    first.logout().unwrap();
    assert!(second.reload());
    assert_eq!(refusal(&second).state, AuthState::NotConfigured);
}

#[test]
fn late_reports_do_not_touch_a_newer_session() {
    let dir = Dir::new();
    let manager = open(dir.config());
    let old = session(TOKEN, CT0);
    manager.import(old.clone()).unwrap();
    open(dir.config()).import(session("newer", CT0)).unwrap();
    // The manager learns about the new file during the report itself.
    manager.report(AuthState::Expired, None);
    assert!(holds(&manager, &session("newer", CT0)));

    for state in [
        AuthState::Expired,
        AuthState::Locked,
        AuthState::RateLimited,
        AuthState::Active,
    ] {
        manager.report_for(&old, state, Some("old".into()));
        let status = manager.status();
        assert_eq!((status.state, status.handle), (AuthState::Unverified, None));
    }
    manager.report_for(&session("newer", "rotated"), AuthState::Expired, None);
    assert_eq!(refusal(&manager).state, AuthState::Expired);
}

#[test]
fn rate_limit_ends_by_itself() {
    let dir = Dir::new();
    let options = TestOptions {
        headless: true,
        rate_limit_backoff: Duration::from_millis(400),
    };
    let manager = SessionManager::with_options(dir.config(), options);
    manager.import(session(TOKEN, CT0)).unwrap();
    manager.report(AuthState::RateLimited, None);
    manager.report(AuthState::Active, None);
    let error = refusal(&manager);
    assert_eq!(error.state, AuthState::RateLimited);
    assert!(error.message.contains("Réessayez après"), "{error}");
    std::thread::sleep(Duration::from_millis(500));
    assert!(holds(&manager, &session(TOKEN, CT0)));
    assert_eq!(manager.status().state, AuthState::Unverified);
}

#[test]
fn refresh_only_updates_the_same_session() {
    let dir = Dir::new();
    let manager = open(dir.config());
    let used = session(TOKEN, CT0);
    manager.refresh(&used, session(TOKEN, "rotated")).unwrap();
    assert!(!dir.file().exists());

    manager.import(used.clone()).unwrap();
    manager.report(AuthState::Active, Some("someone".into()));
    manager.refresh(&used, session(TOKEN, "rotated")).unwrap();
    // A slower page that kept the first value must not bring it back.
    manager.refresh(&used, used.clone()).unwrap();
    manager.refresh(&used, session("other", "x")).unwrap();
    manager.refresh(&used, session(TOKEN, "")).unwrap();
    assert!(holds(&manager, &session(TOKEN, "rotated")));
    assert_eq!(manager.status().state, AuthState::Active);
    let stored = open(dir.config());
    assert!(holds(&stored, &session(TOKEN, "rotated")));
    assert_eq!(stored.status().handle.as_deref(), Some("someone"));

    manager.import(session("newer", CT0)).unwrap();
    manager.refresh(&used, session(TOKEN, "late")).unwrap();
    assert!(holds(&manager, &session("newer", CT0)));
}

#[test]
fn environment_is_used_only_without_a_file() {
    let dir = Dir::new();
    let env = session("fromenv", "envct0");
    let config = || AuthConfig {
        env_cookies: Some(env.clone()),
        ..dir.config()
    };
    let manager = open(config());
    assert!(holds(&manager, &env));
    assert_eq!(manager.status().source, Some("environment"));
    manager
        .refresh(&env, session("fromenv", "rotated"))
        .unwrap();
    assert!(holds(&manager, &session("fromenv", "rotated")) && !dir.file().exists());

    manager.report(AuthState::Expired, None);
    let error = refusal(&manager);
    assert!(
        error.message.contains("X_AUTH_TOKEN") && error.message.contains("x_auth_login"),
        "{error}"
    );
    manager.import(session(TOKEN, CT0)).unwrap();
    for manager in [manager, open(config())] {
        assert!(holds(&manager, &session(TOKEN, CT0)));
        assert_eq!(manager.status().source, Some("session_file"));
    }
}

#[test]
fn logout_forgets_everything() {
    let dir = Dir::new();
    let manager = open(AuthConfig {
        env_cookies: Some(session("fromenv", "envct0")),
        ..dir.config()
    });
    manager.import(session(TOKEN, CT0)).unwrap();
    manager.logout().unwrap();
    assert!(!dir.file().exists());
    let error = refusal(&manager);
    assert_eq!(error.state, AuthState::NotConfigured);
    assert!(error.message.contains("reste valide chez X"), "{error}");
    assert_eq!(manager.status().source, None);
    manager.logout().unwrap();
}

#[test]
fn missing_browser_is_explained() {
    let dir = Dir::new();
    let manager = open(AuthConfig {
        auto_login: true,
        ..dir.config()
    });
    let message = manager.start_login().unwrap_err().to_string();
    assert!(message.contains("X_LOGIN_BROWSER"), "{message}");
    manager.import(session(TOKEN, CT0)).unwrap();
    manager.report(AuthState::Expired, None);
    let status = manager.status();
    assert!(!status.login_in_progress);
    assert_eq!(status.last_login_error, Some(message));
}

// Tests with a real browser. They run one at a time and check that no profile is left behind.

static BROWSER: Mutex<()> = Mutex::const_new(());

fn profiles() -> BTreeSet<PathBuf> {
    fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("x-mcp-login-")
        })
        .collect()
}

/// A sign-in page on the loopback interface.
struct Site {
    dir: Dir,
    url: String,
    visits: Arc<AtomicUsize>,
    before: BTreeSet<PathBuf>,
    _turn: MutexGuard<'static, ()>,
}

const SIGNS_IN: &str = "setTimeout(() => fetch('/signed-in'), 300)";
const CLOSES: &str = "setTimeout(() => window.close(), 300)";
const WAITS: &str = "";

impl Site {
    async fn start(script: &'static str) -> Self {
        let turn = BROWSER.lock().await;
        let visits = Arc::new(AtomicUsize::new(0));
        let counter = visits.clone();
        let page = move || async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Html(format!("<title>Connexion</title><script>{script}</script>"))
        };
        let signed_in = || async {
            AppendHeaders([
                (SET_COOKIE, format!("auth_token={TOKEN}; HttpOnly")),
                (SET_COOKIE, format!("ct0={CT0}")),
                (SET_COOKIE, "other=ignored".to_owned()),
            ])
        };
        let app = Router::new()
            .route("/", get(page))
            .route("/signed-in", get(signed_in));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, app).await });
        Self {
            dir: Dir::new(),
            url,
            visits,
            before: profiles(),
            _turn: turn,
        }
    }

    fn config(&self) -> AuthConfig {
        AuthConfig {
            login_browser: None,
            login_url: self.url.clone(),
            auto_login: true,
            ..self.dir.config()
        }
    }

    fn visits(&self) -> usize {
        self.visits.load(Ordering::SeqCst)
    }

    fn assert_no_profile_left(&self) {
        let left: Vec<_> = profiles().difference(&self.before).cloned().collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

async fn until(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out: {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn window_signs_in_and_cleans_up() {
    let site = Site::start(SIGNS_IN).await;
    let manager = open(site.config());
    manager.login().await.unwrap();
    assert!(holds(&manager, &session(TOKEN, CT0)));
    assert!(holds(&open(site.config()), &session(TOKEN, CT0)));
    let status = manager.status();
    assert_eq!(
        (status.login_in_progress, status.last_login_error),
        (false, None)
    );
    site.assert_no_profile_left();
}

#[tokio::test]
async fn expiry_opens_one_window_and_recovers() {
    let site = Site::start(SIGNS_IN).await;
    let manager = open(site.config());
    manager.import(session("old", CT0)).unwrap();
    // Reported from a thread without a runtime, as the MCP library does.
    let reporter = manager.clone();
    std::thread::spawn(move || {
        for _ in 0..5 {
            reporter.report(AuthState::Expired, None);
        }
    })
    .join()
    .unwrap();
    assert!(refusal(&manager).message.contains("fenêtre"));
    assert!(
        manager
            .start_login()
            .unwrap_err()
            .to_string()
            .contains("déjà ouverte")
    );
    until("sign-in", || !manager.status().login_in_progress).await;
    assert!(holds(&manager, &session(TOKEN, CT0)));
    assert_eq!(site.visits(), 1);
    site.assert_no_profile_left();
}

#[tokio::test]
async fn closed_window_is_not_reopened() {
    let site = Site::start(CLOSES).await;
    let manager = open(site.config());
    manager.import(session(TOKEN, CT0)).unwrap();
    manager.report(AuthState::Expired, None);
    until("window closed", || !manager.status().login_in_progress).await;
    let error = manager.status().last_login_error.unwrap();
    assert!(error.contains("Fenêtre fermée"), "{error}");

    manager.report(AuthState::Expired, None);
    assert!(!manager.status().login_in_progress);
    assert_eq!(refusal(&manager).state, AuthState::Expired);
    assert_eq!(site.visits(), 1);

    let error = manager.login().await.unwrap_err().to_string();
    assert!(error.contains("Fenêtre fermée"), "{error}");
    assert_eq!(site.visits(), 2, "an explicit request opens it again");
    site.assert_no_profile_left();
}

#[tokio::test]
async fn window_times_out() {
    let site = Site::start(WAITS).await;
    let manager = open(AuthConfig {
        login_timeout: Duration::from_secs(2),
        ..site.config()
    });
    let error = manager.login().await.unwrap_err().to_string();
    assert!(error.contains("Délai"), "{error}");
    assert!(!site.dir.file().exists());
    site.assert_no_profile_left();
}

#[tokio::test]
async fn shutdown_closes_the_window() {
    let site = Site::start(WAITS).await;
    let manager = open(site.config());
    manager.start_login().unwrap();
    until("page visited", || site.visits() == 1).await;
    manager.shutdown().await;
    assert!(!manager.status().login_in_progress);
    assert!(
        manager
            .start_login()
            .unwrap_err()
            .to_string()
            .contains("arrête")
    );
    site.assert_no_profile_left();
}

#[tokio::test]
async fn next_start_deletes_only_abandoned_profiles() {
    let _turn = BROWSER.lock().await;
    let plant = |name: String| {
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("Cookies"), "x").unwrap();
        let lock = File::create_new(dir.with_extension("lock")).unwrap();
        (dir, lock)
    };
    let id = rand::random::<u128>();
    let (abandoned, lock) = plant(format!("x-mcp-login-{id:032x}"));
    drop(lock);
    let (in_use, held) = plant(format!("x-mcp-login-{:032x}", id ^ 1));
    held.lock().unwrap();
    let (foreign, _) = plant(format!("x-mcp-login-foreign-{id:x}"));

    let dir = Dir::new();
    let _manager = open(dir.config());
    let gone = |path: &Path| !path.exists() && !path.with_extension("lock").exists();
    until("cleanup", || gone(&abandoned)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(in_use.join("Cookies").exists() && foreign.join("Cookies").exists());
    drop(held);
    for path in [in_use, foreign] {
        let _ = fs::remove_dir_all(&path);
        let _ = fs::remove_file(path.with_extension("lock"));
    }
}
