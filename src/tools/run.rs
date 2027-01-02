//! Running a tool call: deadlines, cancellation, page lifetime, session recovery, results.
use super::XTools;
use crate::{
    auth::{AuthError, AuthState, SessionCookies, SessionManager},
    scraper::XScraper,
};
use anyhow::{Result, anyhow};
use chrono::{SecondsFormat, Utc};
use litemcp::{
    cancel, progress,
    protocol::{CallToolResult, ContentBlock},
};
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
const COOKIES_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(5)
};

/// What an operation does on X. Decides the locking and what a timeout means.
#[derive(Clone, Copy, PartialEq)]
pub enum Access {
    /// Works signed out, so a dead session is not fatal.
    PublicRead,
    Read,
    Write,
}

impl XTools {
    /// Runs one call. Its token is cancelled on shutdown or when the client goes away.
    pub(super) async fn run(
        &self,
        call: impl AsyncFnOnce(&CancellationToken) -> CallToolResult,
    ) -> CallToolResult {
        let _in_progress = self.calls.read().await;
        let ct = self.shutdown.child_token();
        tokio::select! {
            result = call(&ct) => result,
            never = heartbeat(&ct) => match never {},
        }
    }

    /// The only way tools reach X. `op` may run again after an `AuthError`, which the scraper
    /// returns only before anything was submitted.
    pub(super) async fn on_x<T>(
        &self,
        access: Access,
        limit: Duration,
        ct: &CancellationToken,
        op: impl AsyncFn(&XScraper) -> Result<T>,
    ) -> Result<T> {
        let deadline = Instant::now() + limit;
        let _turn = if access == Access::Write {
            let turn = async { Ok(self.writes.lock().await) };
            Some(
                bounded(deadline, ct, turn)
                    .await
                    .map_err(Stop::before_start)?,
            )
        } else {
            None
        };
        with_recovery(&self.session, access, async |cookies| {
            self.with_page(cookies, access, deadline, ct, &op).await
        })
        .await
    }

    /// Runs `op` on a fresh page, which is closed whatever happens.
    async fn with_page<T>(
        &self,
        cookies: Option<&SessionCookies>,
        access: Access,
        deadline: Instant,
        ct: &CancellationToken,
        op: impl AsyncFn(&XScraper) -> Result<T>,
    ) -> Result<T> {
        let page = bounded(deadline, ct, self.browser.new_page(cookies))
            .await
            .map_err(Stop::before_start)?;
        let failure_dir = self.config.browser.failure_dir.clone();
        let scraper = XScraper::new(page, failure_dir);
        let outcome = bounded(deadline, ct, op(&scraper)).await;

        let refused = matches!(&outcome, Err(Stop::Failed(e)) if e.is::<AuthError>());
        if let Some(used) = cookies
            && !refused
        {
            // X renews ct0 as we go; losing the new value would end the session.
            match timeout(COOKIES_TIMEOUT, scraper.page.session_cookies()).await {
                Ok(Ok(Some(now))) => {
                    if let Err(error) = self.session.refresh(used, now) {
                        tracing::warn!("session X non enregistrée : {error:#}");
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(_)) | Err(_) => tracing::warn!("cookies de session illisibles"),
            }
        }
        if timeout(CLOSE_TIMEOUT, scraper.close()).await.is_err() {
            tracing::warn!("la page ne s'est pas fermée à temps");
        }
        outcome.map_err(|stop| match stop {
            Stop::Failed(error) => error,
            stop if access == Access::Write => anyhow!(
                "{stop} pendant l'action : son état est inconnu, elle a pu aboutir. \
                 Vérifiez sur X avant de recommencer"
            ),
            stop => anyhow!(
                "{stop} pendant la lecture de X : réessayez ; si cela persiste, redémarrez le \
                 navigateur (x_browser_control, action « restart »)"
            ),
        })
    }
}

/// Runs `attempt` with the stored session and tells the manager how X received it. A refused
/// session gets one more try if the user signed in again meanwhile, maybe through another process;
/// no other error does.
async fn with_recovery<T>(
    session: &Arc<SessionManager>,
    access: Access,
    attempt: impl AsyncFn(Option<&SessionCookies>) -> Result<T>,
) -> Result<T> {
    let signed_in = async || {
        let mut used = session.cookies()?;
        let mut result = attempt(Some(&used)).await;
        if auth_state(&result).is_some()
            && let Ok(newer) = session.cookies()
            && newer.auth_token != used.auth_token
        {
            used = newer;
            result = attempt(Some(&used)).await;
        }
        match auth_state(&result) {
            Some(state) => session.report_for(&used, state, None),
            // A public page says nothing about the session.
            None if result.is_ok() && access != Access::PublicRead => {
                session.report_for(&used, AuthState::Active, None);
            }
            None => {}
        }
        result
    };
    let result = signed_in().await;
    // Signing out is no way around a rate limit.
    let refused = auth_state(&result).is_some_and(|state| state != AuthState::RateLimited);
    if access == Access::PublicRead && refused {
        attempt(None).await
    } else {
        result
    }
}

fn auth_state<T>(result: &Result<T>) -> Option<AuthState> {
    Some(result.as_ref().err()?.downcast_ref::<AuthError>()?.state)
}

/// Reports progress, which also keeps the connection alive. litemcp learns that a client left only
/// when such a write fails, and only for clients that sent a `progressToken` and accept SSE.
/// Must be polled on the handler's own thread: litemcp binds the request to it.
async fn heartbeat(ct: &CancellationToken) -> Infallible {
    let started = Instant::now();
    loop {
        sleep(HEARTBEAT).await;
        let seconds = started.elapsed().as_secs_f64().round();
        progress::report(seconds, None, Some(&format!("en cours depuis {seconds} s")));
        if cancel::is_cancelled() {
            ct.cancel();
            std::future::pending::<()>().await;
        }
    }
}

#[derive(Debug)]
pub enum Stop {
    Failed(anyhow::Error),
    TimedOut,
    Cancelled,
}

impl Stop {
    fn before_start(self) -> anyhow::Error {
        match self {
            Stop::Failed(error) => error,
            stop => anyhow!("{stop} avant le début : rien n'a été fait sur X"),
        }
    }
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Failed(error) => write!(f, "{error:#}"),
            Stop::TimedOut => f.write_str("Délai dépassé"),
            Stop::Cancelled => f.write_str("Appel annulé"),
        }
    }
}

pub async fn bounded<T>(
    deadline: Instant,
    ct: &CancellationToken,
    work: impl Future<Output = Result<T>>,
) -> Result<T, Stop> {
    tokio::select! {
        biased;
        () = ct.cancelled() => Err(Stop::Cancelled),
        done = timeout_at(deadline, work) => match done {
            Ok(result) => result.map_err(Stop::Failed),
            Err(_) => Err(Stop::TimedOut),
        },
    }
}

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The answer of a write that was confirmed.
pub fn done(action: &str, key: &str, target: &str) -> Value {
    json!({ "success": true, "action": action, key: target, "timestamp": now() })
}

/// Says so when X already was as asked and nothing was submitted.
pub fn already(mut value: Value, unchanged: bool) -> Value {
    if unchanged {
        value["already"] = true.into();
    }
    value
}

pub fn success(value: &Value) -> CallToolResult {
    CallToolResult::from_content([ContentBlock::text(format!("{value:#}"))])
}

pub fn failure(value: &Value) -> CallToolResult {
    CallToolResult {
        is_error: Some(true),
        ..success(value)
    }
}

impl XTools {
    /// `on_x` for a change to the account.
    pub(super) async fn write<T>(
        &self,
        ct: &CancellationToken,
        op: impl AsyncFn(&XScraper) -> Result<T>,
    ) -> Result<T> {
        self.on_x(Access::Write, WRITE_TIMEOUT, ct, op).await
    }

    pub(super) fn respond(&self, tool: &str, result: Result<Value>) -> CallToolResult {
        match result {
            Ok(value) => success(&value),
            Err(error) => self.error(tool, &error),
        }
    }

    pub(super) fn error(&self, tool: &str, error: &anyhow::Error) -> CallToolResult {
        tracing::error!("{tool} : {error:#}");
        let mut value = json!({
            "success": false,
            "error": format!("{error:#}"),
            "status": "error",
            "tool": tool,
            "timestamp": now(),
        });
        if let Some(auth) = error.downcast_ref::<AuthError>() {
            // Signing in again would not lift a rate limit: only waiting does.
            value["status"] = if auth.state == AuthState::RateLimited {
                "rate_limited".into()
            } else {
                "auth_required".into()
            };
            value["auth_state"] = json!(auth.state);
            value["hint"] = self
                .session
                .status()
                .hint
                .unwrap_or_else(|| auth.message.clone())
                .into();
        }
        failure(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::{super::*, *};
    use litemcp::{client::Client, zod};
    use std::{
        cell::Cell,
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        sync::mpsc,
    };

    const OLD: &str = "0ldsecretvalue";
    const NEW: &str = "newsecretvalue";

    fn cookies(value: &str) -> SessionCookies {
        SessionCookies {
            auth_token: value.to_string().into(),
            ct0: value.to_string().into(),
        }
    }

    /// Signed in with `OLD`.
    fn signed_in() -> Arc<XTools> {
        let state = test_state(&[]);
        state.session.import(cookies(OLD)).unwrap();
        state
    }

    fn refused(state: AuthState) -> Result<String> {
        Err(AuthError::new(state).into())
    }

    /// What another x-mcp process does when the user signs in there.
    fn sign_in_elsewhere(state: &XTools) {
        SessionManager::new(state.config.auth.clone())
            .import(cookies(NEW))
            .unwrap();
    }

    #[tokio::test]
    async fn an_expired_session_is_reported_and_not_retried() {
        let state = signed_in();
        let attempts = Cell::new(0);
        let result = with_recovery(&state.session, Access::Write, async |_| {
            attempts.set(attempts.get() + 1);
            refused(AuthState::Expired)
        })
        .await;
        assert_eq!(auth_state(&result), Some(AuthState::Expired));
        assert_eq!(attempts.get(), 1);
        assert_eq!(state.session.status().state, AuthState::Expired);

        // Known to be dead: X is not contacted again.
        let result = with_recovery(&state.session, Access::Read, async |_| {
            attempts.set(attempts.get() + 1);
            Ok(String::new())
        })
        .await;
        assert_eq!(auth_state(&result), Some(AuthState::Expired));
        assert_eq!(attempts.get(), 1);
    }

    #[tokio::test]
    async fn a_sign_in_elsewhere_gives_exactly_one_retry() {
        for second_works in [true, false] {
            let state = signed_in();
            let attempts = Cell::new(0);
            let result = with_recovery(&state.session, Access::Write, async |session| {
                attempts.set(attempts.get() + 1);
                let session = session.unwrap().auth_token.to_string();
                if session == OLD {
                    sign_in_elsewhere(&state);
                } else if second_works {
                    return Ok(session);
                }
                refused(AuthState::Expired)
            })
            .await;
            assert_eq!(attempts.get(), 2);
            let (value, expected) = if second_works {
                (Some(NEW.to_string()), AuthState::Active)
            } else {
                (None, AuthState::Expired)
            };
            assert_eq!(result.ok(), value);
            assert_eq!(state.session.status().state, expected);
        }
    }

    #[tokio::test]
    async fn an_ordinary_error_is_never_retried() {
        let state = signed_in();
        let attempts = Cell::new(0);
        let result = with_recovery(&state.session, Access::Write, async |_| {
            attempts.set(attempts.get() + 1);
            sign_in_elsewhere(&state);
            Err::<(), _>(anyhow!("bouton introuvable"))
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "bouton introuvable");
        assert_eq!(attempts.get(), 1);
        assert_eq!(state.session.status().state, AuthState::Unverified);
    }

    #[tokio::test]
    async fn public_reads_fall_back_to_signed_out() {
        let read = async |session: Option<&SessionCookies>| match session {
            Some(_) => refused(AuthState::Expired),
            None => Ok("signed out".to_string()),
        };
        let expired = signed_in();
        let absent = test_state(&[]);
        for state in [&expired, &absent] {
            let result = with_recovery(&state.session, Access::PublicRead, read).await;
            assert_eq!(result.unwrap(), "signed out");
        }
        assert_eq!(expired.session.status().state, AuthState::Expired);
        let result = with_recovery(&absent.session, Access::Read, read).await;
        assert_eq!(auth_state(&result), Some(AuthState::NotConfigured));

        let limited = signed_in();
        let result = with_recovery(&limited.session, Access::PublicRead, async |session| {
            assert!(session.is_some());
            refused(AuthState::RateLimited)
        });
        assert_eq!(auth_state(&result.await), Some(AuthState::RateLimited));
    }

    #[test]
    fn auth_failures_tell_the_agent_what_to_do() {
        let state = signed_in();
        let result = state.error("like_x_tweet", &AuthError::new(AuthState::Expired).into());
        assert_eq!(result.is_error, Some(true));
        let text = serde_json::to_string(&result.content).unwrap();
        for expected in ["auth_required", "expired", "hint", "like_x_tweet"] {
            assert!(text.contains(expected), "{expected} : {text}");
        }
        assert!(!text.contains(OLD));

        let limited = state.error(
            "like_x_tweet",
            &AuthError::new(AuthState::RateLimited).into(),
        );
        let text = serde_json::to_string(&limited.content).unwrap();
        assert!(!text.contains("auth_required"), "{text}");
    }

    #[tokio::test]
    async fn bounded_reports_why_it_stopped() {
        let soon = || Instant::now() + Duration::from_millis(20);
        let ct = CancellationToken::new();
        let never = std::future::pending::<Result<()>>;
        assert!(matches!(
            bounded(soon(), &ct, never()).await,
            Err(Stop::TimedOut)
        ));
        assert!(matches!(bounded(soon(), &ct, async { Ok(7) }).await, Ok(7)));
        ct.cancel();
        assert!(matches!(
            bounded(soon(), &ct, never()).await,
            Err(Stop::Cancelled)
        ));
    }

    #[tokio::test]
    async fn a_write_waits_its_turn_and_says_nothing_was_done() {
        let state = signed_in();
        let _busy = state.writes.lock().await;
        let limit = Duration::from_millis(50);
        let error = state
            .on_x(
                Access::Write,
                limit,
                &CancellationToken::new(),
                async |_| Ok(()),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("rien n'a été fait"), "{error}");
    }

    /// Serves a tool that only ends when cancelled; each cancellation sends a message.
    fn endless_server(
        runtime: &tokio::runtime::Runtime,
    ) -> (Arc<XTools>, SocketAddr, mpsc::Receiver<()>) {
        let state = test_state(&[]);
        let (sender, cancelled) = mpsc::channel();
        let registrar = Registrar {
            builder: ServerBuilder::new("test", "0")
                .legacy(true)
                .no_tool_timeout(),
            state: state.clone(),
            runtime: runtime.handle().clone(),
            denied: Vec::new(),
        };
        let endless = async move |_: &XTools, _: Value, ct: &CancellationToken| {
            ct.cancelled().await;
            sender.send(()).unwrap();
            failure(&json!("annulé"))
        };
        let builder = registrar
            .tool("endless", read_only("Sans fin"), "", zod::object(), endless)
            .builder;
        let server = builder.bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        std::thread::spawn(move || server.serve());
        (state, address, cancelled)
    }

    #[test]
    fn a_client_that_leaves_cancels_its_call() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (_state, address, cancelled) = endless_server(&runtime);
        let body = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "endless", "arguments": {}, "_meta": { "progressToken": "t" } },
        })
        .to_string();
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut received = String::new();
        let mut chunk = [0; 1024];
        while !received.contains("notifications/progress") {
            let read = stream.read(&mut chunk).unwrap();
            assert_ne!(read, 0, "connexion fermée : {received}");
            received.push_str(&String::from_utf8_lossy(&chunk[..read]));
        }
        assert!(cancelled.try_recv().is_err());
        drop(stream);
        cancelled
            .recv_timeout(Duration::from_secs(10))
            .expect("appel annulé");
    }

    #[test]
    fn closing_ends_the_calls_in_progress() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (state, address, cancelled) = endless_server(&runtime);
        let call = std::thread::spawn(move || {
            Client::new(format!("http://{address}/mcp")).call_tool("endless", json!({}))
        });
        while state.calls.try_write().is_ok() {
            std::thread::sleep(Duration::from_millis(10));
        }
        runtime.block_on(state.close());
        cancelled
            .try_recv()
            .expect("appel annulé avant la fin de close");
        assert!(call.join().unwrap().is_err());
    }
}
