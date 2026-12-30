//! CDP over WebSocket: request/response matching and event broadcast.
//! Used for Obscura's pages, and by `auth` for the sign-in window.
use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        Message, client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig,
    },
};
use tokio_util::sync::CancellationToken;

/// A little above the server's own OBSCURA_CDP_COMMAND_TIMEOUT_MS.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(95);
/// Response bodies up to 16 MiB arrive JSON-escaped or in base64.
const MAX_MESSAGE: usize = 256 << 20;

#[derive(Debug)]
pub enum CdpError {
    /// The socket closed: Obscura stopped, or the page was closed.
    Closed,
    Timeout(String),
    /// Error reply from Obscura.
    Remote {
        method: String,
        message: String,
    },
    /// Exception thrown by page JavaScript.
    Js(String),
}

impl fmt::Display for CdpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("browser connection closed"),
            Self::Timeout(method) => write!(f, "{method} timed out"),
            Self::Remote { method, message } => write!(f, "{method}: {message}"),
            Self::Js(message) => write!(f, "page script failed: {message}"),
        }
    }
}

impl std::error::Error for CdpError {}

#[derive(Debug, Clone)]
pub struct Event {
    pub method: String,
    pub params: Value,
}

type Reply = Result<Value, CdpError>;

struct Inner {
    out: mpsc::UnboundedSender<Message>,
    /// `None` once the socket is closed, so no call can be queued after that.
    pending: Mutex<Option<HashMap<u64, oneshot::Sender<Reply>>>>,
    subscribers: Mutex<Vec<mpsc::UnboundedSender<Event>>>,
    next_id: AtomicU64,
    closed: CancellationToken,
}

/// One connection. Clones share it.
#[derive(Clone)]
pub struct Cdp(Arc<Inner>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cdp {
    /// `token` is sent as a bearer token.
    pub async fn connect(url: &str, token: Option<&str>) -> Result<Self> {
        let mut request = url.into_client_request()?;
        if let Some(token) = token {
            let mut value: HeaderValue = format!("Bearer {token}").parse()?;
            value.set_sensitive(true);
            request.headers_mut().insert("Authorization", value);
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (socket, _) = connect_async_with_config(request, Some(config), true)
            .await
            .context("cannot connect to the browser")?;
        let (mut sink, mut stream) = socket.split();
        let (out, mut outgoing) = mpsc::unbounded_channel();
        let cdp = Self(Arc::new(Inner {
            out,
            pending: Mutex::new(Some(HashMap::new())),
            subscribers: Mutex::default(),
            next_id: AtomicU64::new(1),
            closed: CancellationToken::new(),
        }));

        let closed = cdp.0.closed.clone();
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    _ = closed.cancelled() => break,
                    message = outgoing.recv() => message,
                };
                let Some(message) = message else { break };
                let last = matches!(message, Message::Close(_));
                if sink.send(message).await.is_err() || last {
                    break;
                }
            }
        });

        let reader = cdp.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                if let Message::Text(text) = message {
                    reader.receive(&text);
                }
            }
            reader.shut_down();
        });
        Ok(cdp)
    }

    fn receive(&self, text: &str) {
        let Ok(mut message) = serde_json::from_str::<Value>(text) else {
            tracing::warn!("unreadable CDP message");
            return;
        };
        if let Some(id) = message["id"].as_u64() {
            let Some(waiter) = lock(&self.0.pending).as_mut().and_then(|p| p.remove(&id)) else {
                return;
            };
            let reply = match message["error"]["message"].as_str() {
                Some(error) => Err(CdpError::Remote {
                    method: String::new(),
                    message: error.to_owned(),
                }),
                None if !message["error"].is_null() => Err(CdpError::Remote {
                    method: String::new(),
                    message: message["error"].to_string(),
                }),
                None => Ok(message["result"].take()),
            };
            let _ = waiter.send(reply);
        } else if let Some(method) = message["method"].as_str() {
            let event = Event {
                method: method.to_owned(),
                params: message["params"].take(),
            };
            lock(&self.0.subscribers).retain(|s| s.send(event.clone()).is_ok());
        }
    }

    /// Fails every pending call and ends every event stream.
    fn shut_down(&self) {
        self.0.closed.cancel();
        let pending = lock(&self.0.pending).take();
        for waiter in pending.into_iter().flat_map(HashMap::into_values) {
            let _ = waiter.send(Err(CdpError::Closed));
        }
        lock(&self.0.subscribers).clear();
    }

    /// Events from now on; the stream ends when the socket closes.
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<Event> {
        let (tx, rx) = mpsc::unbounded_channel();
        if !self.0.closed.is_cancelled() {
            lock(&self.0.subscribers).push(tx);
        }
        rx
    }

    fn message(id: u64, method: &str, params: Value, session: Option<&str>) -> Message {
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        Message::text(message.to_string())
    }

    /// `session` is the target's session id, `None` for the browser itself.
    pub async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Reply {
        self.call_within(COMMAND_TIMEOUT, method, params, session)
            .await
    }

    pub async fn call_within(
        &self,
        timeout: Duration,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Reply {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.0.pending)
            .as_mut()
            .ok_or(CdpError::Closed)?
            .insert(id, tx);
        let _ = self.0.out.send(Self::message(id, method, params, session));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Err(CdpError::Remote { message, .. }))) => Err(CdpError::Remote {
                method: method.to_owned(),
                message,
            }),
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => {
                if let Some(pending) = lock(&self.0.pending).as_mut() {
                    pending.remove(&id);
                }
                Err(CdpError::Timeout(method.to_owned()))
            }
        }
    }

    /// Sends a command whose reply does not matter. Usable from `Drop`.
    pub fn notify(&self, method: &str, params: Value, session: Option<&str>) {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.0.out.send(Self::message(id, method, params, session));
    }

    /// Starts the closing handshake. Obscura then destroys the pages of this connection.
    pub fn close(&self) {
        let _ = self.0.out.send(Message::Close(None));
    }

    /// Closes and waits, within reason, for the other side.
    pub async fn close_and_wait(&self) {
        self.close();
        if tokio::time::timeout(Duration::from_secs(5), self.0.closed.cancelled())
            .await
            .is_err()
        {
            self.shut_down();
        }
    }
}
