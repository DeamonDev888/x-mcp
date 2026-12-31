//! X session: sign-in, encrypted storage, state tracking and recovery.
//!
//! The user signs in by hand in a visible browser window; this program never sees the password.
mod login;
mod store;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::Serialize;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use store::{LoadError, Session, Stamp, Store};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// What X currently thinks of our session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    /// No cookies are stored.
    NotConfigured,
    /// Cookies are stored but were not checked yet.
    Unverified,
    Active,
    /// X refused the stored cookies: a new sign-in is needed.
    Expired,
    /// X asks the owner to unlock or verify the account by hand.
    Locked,
    Suspended,
    RateLimited,
}

/// Session cookies, equivalent to a password. No `Debug` or `Serialize` on purpose.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionCookies {
    pub auth_token: Zeroizing<String>,
    pub ct0: Zeroizing<String>,
}

/// An authentication problem. Travels inside `anyhow::Error`; get it back with `downcast_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthError {
    pub state: AuthState,
    /// What happened and what the user should do, in French.
    pub message: String,
}

impl AuthError {
    /// Uses the standard message for this state.
    pub fn new(state: AuthState) -> Self {
        let message = match state {
            AuthState::NotConfigured => {
                "Aucune session X. Lancez l'outil x_auth_login (ou `x-mcp login`) et connectez-vous dans la fenêtre."
            }
            AuthState::Expired => {
                "Session X expirée ou déconnectée. Reconnectez-vous avec x_auth_login (ou `x-mcp login`)."
            }
            AuthState::Locked => {
                "X demande une vérification du compte. Ouvrez x_auth_login et terminez-la vous-même dans la fenêtre."
            }
            AuthState::Suspended => {
                "Le compte X est suspendu. Rien à corriger ici : voyez avec le support de X."
            }
            AuthState::RateLimited => {
                "X limite temporairement les requêtes. Attendez avant de réessayer."
            }
            AuthState::Unverified | AuthState::Active => "État de session X inattendu.",
        };
        Self {
            state,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for AuthError {}

#[derive(Clone)]
pub struct AuthConfig {
    /// Encrypted session file. X_SESSION_FILE, default `session.dat` in the project root.
    pub session_file: PathBuf,
    /// Chrome or Edge used for the sign-in window. X_LOGIN_BROWSER, else auto-detected.
    pub login_browser: Option<PathBuf>,
    /// X_LOGIN_URL is not configurable; tests override this field.
    pub login_url: String,
    /// Open the window by itself, once, when a session expires. X_AUTO_LOGIN, default true.
    pub auto_login: bool,
    /// How long the window waits for the user. X_LOGIN_TIMEOUT_SECS, default 600.
    pub login_timeout: Duration,
    /// Cookies from X_AUTH_TOKEN / X_CT0; used only when no session file exists.
    pub env_cookies: Option<SessionCookies>,
}

/// Safe to show: never contains a cookie.
#[derive(Debug, Clone, Serialize)]
pub struct AuthStatus {
    pub state: AuthState,
    pub handle: Option<String>,
    /// `session_file`, `environment` or null.
    pub source: Option<&'static str>,
    /// RFC 3339.
    pub last_checked: Option<String>,
    pub login_in_progress: bool,
    pub last_login_error: Option<String>,
    /// Next step for the user, when there is one.
    pub hint: Option<String>,
}

/// Test hooks, not reachable from the configuration.
#[doc(hidden)]
pub struct TestOptions {
    pub headless: bool,
    pub rate_limit_backoff: Duration,
    /// Directory of the throwaway browser profiles. A test gives its own, so that the windows of
    /// other processes are not mistaken for its own.
    pub profile_root: PathBuf,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            headless: false,
            rate_limit_backoff: Duration::from_secs(15 * 60),
            profile_root: std::env::temp_dir(),
        }
    }
}

/// `None` while the window is open; the error is a message for the user.
type Outcome = Option<Result<(), String>>;

const FROM_FILE: &str = "session_file";
const FROM_ENV: &str = "environment";

pub struct SessionManager {
    config: AuthConfig,
    options: TestOptions,
    store: Store,
    /// Cancelled when the server stops; each window has a child token.
    stop: CancellationToken,
    inner: Mutex<Inner>,
}

struct Inner {
    state: AuthState,
    session: Option<Session>,
    source: Option<&'static str>,
    /// Session file as last read or written.
    stamp: Option<Stamp>,
    /// Emptied by `logout`.
    env: Option<SessionCookies>,
    /// Why the session file cannot be used.
    unreadable: Option<String>,
    limited_until: Option<(Instant, DateTime<Local>)>,
    last_checked: Option<DateTime<Utc>>,
    /// The window already opened by itself for the current session.
    auto_opened: bool,
    logged_out: bool,
    login: Option<Login>,
    last_login_error: Option<String>,
}

struct Login {
    cancel: CancellationToken,
    outcome: watch::Receiver<Outcome>,
}

impl SessionManager {
    /// Loads the stored session if any. An unreadable file is reported by `status`, not fatal.
    pub fn new(config: AuthConfig) -> Arc<Self> {
        Self::with_options(config, TestOptions::default())
    }

    #[doc(hidden)]
    pub fn with_options(config: AuthConfig, options: TestOptions) -> Arc<Self> {
        let profiles = options.profile_root.clone();
        std::thread::spawn(move || login::clean_leftovers(&profiles));
        let mut inner = Inner {
            state: AuthState::NotConfigured,
            session: None,
            source: None,
            stamp: None,
            env: config.env_cookies.clone(),
            unreadable: None,
            limited_until: None,
            last_checked: None,
            auto_opened: false,
            logged_out: false,
            login: None,
            last_login_error: None,
        };
        inner.replace(None);
        let manager = Self {
            store: Store {
                path: config.session_file.clone(),
            },
            config,
            options,
            stop: CancellationToken::new(),
            inner: Mutex::new(inner),
        };
        drop(manager.current());
        Arc::new(manager)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the state after bringing it up to date with the clock and the session file.
    fn current(&self) -> MutexGuard<'_, Inner> {
        let mut inner = self.lock();
        self.sync(&mut inner);
        if inner
            .limited_until
            .is_some_and(|(until, _)| Instant::now() >= until)
        {
            inner.limited_until = None;
            inner.state = AuthState::Unverified;
        }
        inner
    }

    /// Picks up a file changed by another process; true if the cookies are now different.
    fn sync(&self, inner: &mut Inner) -> bool {
        let loaded = self.store.stamp().map_err(LoadError::Io).and_then(|stamp| {
            if stamp == inner.stamp {
                return Ok(None);
            }
            self.store
                .load()
                .map(|session| Some((stamp, session)))
                .map_err(|e| match e {
                    LoadError::Io(_) => e,
                    // Remember the stamp, so that a bad file is decrypted once.
                    LoadError::Unreadable(_) => {
                        inner.stamp = stamp;
                        e
                    }
                })
        });
        let reason = match loaded {
            Ok(None) => return false,
            Ok(Some((stamp, session))) => {
                inner.stamp = stamp;
                return inner.replace(session);
            }
            Err(LoadError::Io(e)) => {
                tracing::warn!("cannot read the session file: {e}");
                if inner.source == Some(FROM_FILE) {
                    return false;
                }
                e.to_string()
            }
            Err(LoadError::Unreadable(reason)) => reason.to_owned(),
        };
        // The environment is not used instead: it may belong to another account.
        let changed = inner.session.is_some();
        inner.forget();
        inner.unreadable = Some(format!(
            "Fichier de session illisible ({}) : {reason}. Reconnectez-vous avec x_auth_login (ou `x-mcp login`) : \
             il sera remplacé.",
            self.store.path.display()
        ));
        changed
    }

    /// Current cookies; `AuthError` when there are none or when the state forbids going further
    /// (known-expired sessions fail fast instead of hitting X again).
    pub fn cookies(&self) -> Result<SessionCookies> {
        let inner = self.current();
        match &inner.session {
            Some(session) if matches!(inner.state, AuthState::Unverified | AuthState::Active) => {
                Ok(session.cookies.clone())
            }
            _ => Err(inner.error().into()),
        }
    }

    pub fn status(&self) -> AuthStatus {
        let inner = self.current();
        let usable = matches!(inner.state, AuthState::Unverified | AuthState::Active);
        AuthStatus {
            state: inner.state,
            handle: inner.session.as_ref().and_then(|s| s.handle.clone()),
            source: inner.source,
            last_checked: inner
                .last_checked
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
            login_in_progress: inner.login.is_some(),
            last_login_error: inner.last_login_error.clone(),
            hint: (!usable || inner.login.is_some()).then(|| inner.error().message),
        }
    }

    /// Records what a page showed. On `Expired`, may open the sign-in window (`auto_login`).
    ///
    /// Prefer `report_for`: this one assumes that the page used the current session.
    pub fn report(self: &Arc<Self>, state: AuthState, handle: Option<String>) {
        self.record(None, state, handle);
    }

    /// Like `report`, but ignored when `used` is no longer the current session, so that a slow page
    /// opened before a new sign-in cannot mark the new session as expired.
    pub fn report_for(
        self: &Arc<Self>,
        used: &SessionCookies,
        state: AuthState,
        handle: Option<String>,
    ) {
        self.record(Some(used), state, handle);
    }

    fn record(
        self: &Arc<Self>,
        used: Option<&SessionCookies>,
        state: AuthState,
        handle: Option<String>,
    ) {
        use AuthState::*;
        let mut inner = self.lock();
        let replaced = self.sync(&mut inner);
        let Some(session) = &inner.session else {
            return;
        };
        let outdated = match used {
            // ct0 is rotated during a session; auth_token identifies it.
            Some(used) => used.auth_token != session.cookies.auth_token,
            None => replaced,
        };
        // `cookies` refuses these states, so whatever comes next is a late result.
        let settled = matches!(inner.state, Expired | Locked | Suspended);
        if outdated || settled || matches!(state, NotConfigured | Unverified) {
            return;
        }
        inner.last_checked = Some(Utc::now());
        match state {
            Active if inner.limited_until.is_some() => return,
            RateLimited => {
                let backoff = self.options.rate_limit_backoff;
                inner.limited_until = Some((Instant::now() + backoff, Local::now() + backoff));
            }
            _ => inner.limited_until = None,
        }
        if inner.state != state {
            tracing::info!(?state, "X session state changed");
        }
        inner.state = state;
        if state == Active {
            self.remember_handle(&mut inner, handle);
        }
        if state == Expired && self.config.auto_login && !inner.auto_opened && inner.login.is_none()
        {
            inner.auto_opened = true;
            if let Err(e) = self.open_window(&mut inner) {
                tracing::warn!("cannot open the sign-in window: {e:#}");
            }
        }
    }

    fn remember_handle(&self, inner: &mut Inner, handle: Option<String>) {
        let handle = handle
            .map(|h| h.trim().trim_start_matches('@').to_owned())
            .filter(|h| !h.is_empty());
        let from_file = inner.source == Some(FROM_FILE);
        let Some(session) = &mut inner.session else {
            return;
        };
        if handle.is_none() || handle == session.handle {
            return;
        }
        session.handle = handle;
        if from_file {
            match self.store.save(session) {
                Ok(stamp) => inner.stamp = Some(stamp),
                Err(e) => tracing::warn!("cannot save the X handle: {e:#}"),
            }
        }
    }

    /// Stores cookies rotated by X. No-op if unchanged or if a newer login replaced the session.
    ///
    /// Cookies from the environment are updated in memory only: a session file would take
    /// priority over the variables at the next start.
    pub fn refresh(&self, used: &SessionCookies, now: SessionCookies) -> Result<()> {
        let mut inner = self.current();
        let from_file = inner.source == Some(FROM_FILE);
        let Some(session) = &mut inner.session else {
            return Ok(());
        };
        let same_session =
            now.auth_token == used.auth_token && session.cookies.auth_token == used.auth_token;
        if !same_session
            || now.ct0.is_empty()
            || now.ct0 == used.ct0
            || now.ct0 == session.cookies.ct0
        {
            return Ok(());
        }
        session.cookies.ct0 = now.ct0;
        if from_file {
            inner.stamp = Some(self.store.save(session)?);
        }
        Ok(())
    }

    /// Re-reads the session file; true if it now holds different cookies (another process signed in).
    ///
    /// `cookies`, `status` and `report` already do it.
    pub fn reload(&self) -> bool {
        self.sync(&mut self.lock())
    }

    /// Opens the window and returns at once; progress is in `status`. One window at a time.
    ///
    /// Works from any thread, with or without a tokio runtime.
    pub fn start_login(self: &Arc<Self>) -> Result<()> {
        self.open_explicitly().map(drop)
    }

    /// Same, but waits for the outcome (CLI). Dropping the future closes the window.
    pub async fn login(self: &Arc<Self>) -> Result<()> {
        let (cancel, mut outcome) = self.open_explicitly()?;
        let _close_on_drop = cancel.drop_guard();
        let outcome = outcome
            .wait_for(Option::is_some)
            .await
            .context("fenêtre de connexion interrompue")?
            .clone();
        outcome
            .unwrap_or(Ok(()))
            .map_err(|message| anyhow!(message))
    }

    fn open_explicitly(self: &Arc<Self>) -> Result<(CancellationToken, watch::Receiver<Outcome>)> {
        let mut inner = self.current();
        if inner.login.is_some() {
            bail!("Une fenêtre de connexion X est déjà ouverte : terminez-y la connexion.");
        }
        inner.auto_opened = false;
        self.open_window(&mut inner)?;
        let login = inner
            .login
            .as_ref()
            .context("fenêtre de connexion interrompue")?;
        Ok((login.cancel.clone(), login.outcome.clone()))
    }

    /// The window lives in its own thread, since callers may have no runtime.
    fn open_window(self: &Arc<Self>, inner: &mut Inner) -> Result<()> {
        if self.stop.is_cancelled() {
            bail!("Le serveur s'arrête : connexion impossible.");
        }
        let browser = login::find_browser(self.config.login_browser.as_deref())
            .inspect_err(|e| inner.last_login_error = Some(e.to_string()))?;
        let cancel = self.stop.child_token();
        let request = login::Request {
            browser,
            url: self.config.login_url.clone(),
            timeout: self.config.login_timeout,
            headless: self.options.headless,
            cancel: cancel.clone(),
            profile_root: self.options.profile_root.clone(),
        };
        let (sender, outcome) = watch::channel(None);
        // Weak: an open window must not keep a dropped manager alive.
        let manager = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("x-login".into())
            .spawn(move || {
                let save = |cookies| {
                    let manager = manager.upgrade().context("le serveur s'arrête")?;
                    let mut inner = manager.lock();
                    if request.cancel.is_cancelled() {
                        bail!("Connexion interrompue.");
                    }
                    manager.store_new(&mut inner, cookies)
                };
                let result = catch_unwind(AssertUnwindSafe(|| login::run(&request, save)))
                    .unwrap_or_else(|_| Err(anyhow!("Erreur interne de la fenêtre de connexion.")))
                    .map_err(|e| format!("{e:#}"));
                if let Err(message) = &result {
                    tracing::warn!("X sign-in not completed: {message}");
                }
                if let Some(manager) = manager.upgrade() {
                    let mut inner = manager.lock();
                    inner.login = None;
                    inner.last_login_error = result.clone().err();
                }
                sender.send_replace(Some(result));
            })?;
        inner.last_login_error = None;
        inner.login = Some(Login { cancel, outcome });
        Ok(())
    }

    /// Saves cookies typed by the user in a terminal.
    pub fn import(&self, cookies: SessionCookies) -> Result<()> {
        let clean = |name: &str, value: &str| {
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
                bail!("Cookie {name} invalide : copiez seulement sa valeur (lettres et chiffres).");
            }
            Ok(Zeroizing::new(value.to_owned()))
        };
        let cookies = SessionCookies {
            auth_token: clean("auth_token", &cookies.auth_token)?,
            ct0: clean("ct0", &cookies.ct0)?,
        };
        self.store_new(&mut self.current(), cookies)
    }

    fn store_new(&self, inner: &mut Inner, cookies: SessionCookies) -> Result<()> {
        let session = Session {
            cookies,
            handle: None,
        };
        let stamp = self.store.save(&session)?;
        // Even for the same cookies, the user wants a fresh start.
        inner.forget();
        inner.replace(Some(session));
        inner.stamp = Some(stamp);
        inner.last_login_error = None;
        Ok(())
    }

    /// Deletes the local session. Does not sign out other devices.
    ///
    /// Also forgets the cookies of the environment, until the next start, and closes a sign-in window.
    pub fn logout(&self) -> Result<()> {
        let mut inner = self.lock();
        self.store.delete()?;
        if let Some(login) = &inner.login {
            login.cancel.cancel();
        }
        inner.env = None;
        inner.stamp = None;
        inner.forget();
        inner.logged_out = true;
        Ok(())
    }

    /// Closes the sign-in window, deletes its profile and refuses new ones. Call when the server stops.
    pub async fn shutdown(&self) {
        self.stop.cancel();
        let outcome = self
            .lock()
            .login
            .as_ref()
            .map(|login| login.outcome.clone());
        if let Some(mut outcome) = outcome {
            let _ =
                tokio::time::timeout(Duration::from_secs(15), outcome.wait_for(Option::is_some))
                    .await;
        }
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Inner {
    fn forget(&mut self) {
        self.state = AuthState::NotConfigured;
        self.session = None;
        self.source = None;
        self.unreadable = None;
        self.limited_until = None;
        self.last_checked = None;
        self.auto_opened = false;
        self.logged_out = false;
    }

    /// Installs the content of the session file, or else the environment; true if the cookies differ.
    fn replace(&mut self, stored: Option<Session>) -> bool {
        let source = if stored.is_some() {
            FROM_FILE
        } else {
            FROM_ENV
        };
        let next = stored.or_else(|| {
            self.env.clone().map(|cookies| Session {
                cookies,
                handle: None,
            })
        });
        let old = self.session.as_ref().map(|s| &s.cookies);
        let new = next.as_ref().map(|s| &s.cookies);
        let changed = old != new;
        if old.map(|c| &c.auth_token) != new.map(|c| &c.auth_token) {
            self.forget();
        }
        // The same session with another ct0 deserves a new try, unless X only asked to slow down.
        let retry = changed && self.limited_until.is_none() && self.state != AuthState::Active;
        if next.is_none() {
            self.state = AuthState::NotConfigured;
        } else if retry {
            self.state = AuthState::Unverified;
        }
        self.source = next.is_some().then_some(source);
        self.session = next;
        self.unreadable = None;
        changed
    }

    /// Why X cannot be used now, or what to do in the open window.
    fn error(&self) -> AuthError {
        let mut error = AuthError::new(self.state);
        if self.login.is_some() {
            error.message =
                "Une fenêtre de connexion X est ouverte : connectez-vous dedans, puis réessayez."
                    .into();
        } else if let Some(message) = &self.unreadable {
            error.message.clone_from(message);
        } else if self.logged_out {
            error.message = "Session locale supprimée. Elle reste valide chez X : pour la révoquer, ouvrez \
                 Paramètres > Sécurité > Applications et sessions. Reconnectez-vous avec x_auth_login."
                .into();
        } else if let Some((_, until)) = self.limited_until {
            error.message = format!(
                "X limite temporairement les requêtes. Réessayez après {}.",
                until.format("%H:%M")
            );
        } else if self.state == AuthState::Expired && self.source == Some(FROM_ENV) {
            error.message = "Les cookies X_AUTH_TOKEN / X_CT0 ont expiré. Connectez-vous avec x_auth_login (ou \
                 `x-mcp login`) : la session enregistrée remplacera ces variables."
                .into();
        }
        error
    }
}
