//! CDP over WebSocket: request/response matching and event broadcast.
//! Used for Obscura's pages, and by `auth` for the sign-in window.
use super::lock;
use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::sleep,
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{
        Message, client::IntoClientRequest, http::HeaderValue, protocol::WebSocketConfig,
    },
};
use tokio_util::sync::CancellationToken;

/// A little above the server's own OBSCURA_CDP_COMMAND_TIMEOUT_MS.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(95);
/// The handshake is local and immediate, unless the browser is frozen.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the other side has to answer a close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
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
        let handshake = connect_async_with_config(request, Some(config), true);
        let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, handshake)
            .await
            .context("the browser does not answer")?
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

        // Both tasks end with `shut_down`, and each stops the other.
        let writer = cdp.clone();
        tokio::spawn(async move {
            let closed = &writer.0.closed;
            let send = async {
                while let Some(message) = outgoing.recv().await {
                    let last = matches!(message, Message::Close(_));
                    if sink.send(message).await.is_err() {
                        break;
                    }
                    if last {
                        // The reader ends first if the other side answers.
                        sleep(CLOSE_TIMEOUT).await;
                        break;
                    }
                }
            };
            tokio::select! {
                _ = closed.cancelled() => {}
                () = send => writer.shut_down(),
            }
        });

        let reader = cdp.clone();
        tokio::spawn(async move {
            let receive = async {
                while let Some(Ok(message)) = stream.next().await {
                    if let Message::Text(text) = message {
                        reader.receive(&text);
                    }
                }
            };
            tokio::select! {
                _ = reader.0.closed.cancelled() => {}
                () = receive => {}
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
        if tokio::time::timeout(CLOSE_TIMEOUT, self.0.closed.cancelled())
            .await
            .is_err()
        {
            self.shut_down();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// A server that completes the handshake, then never reads nor answers.
    #[tokio::test]
    async fn closing_does_not_depend_on_the_other_side() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            std::future::pending::<()>().await;
        });
        let cdp = Cdp::connect(&url, None).await.unwrap();
        let mut events = cdp.subscribe();
        let pending = tokio::spawn({
            let cdp = cdp.clone();
            async move { cdp.call("Page.enable", json!({}), None).await }
        });
        tokio::task::yield_now().await;
        cdp.close();
        let limit = CLOSE_TIMEOUT * 2;
        let reply = tokio::time::timeout(limit, pending).await.unwrap().unwrap();
        assert!(matches!(reply, Err(CdpError::Closed)), "{reply:?}");
        assert!(events.recv().await.is_none());
        server.abort();
    }
}
