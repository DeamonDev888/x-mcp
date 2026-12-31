//! One browser tab. The API covers only what the scraper needs.
use super::{
    Slot,
    cdp::{Cdp, CdpError, Event},
};
use crate::auth::SessionCookies;
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, time::Duration};
use tokio::{
    sync::{mpsc::UnboundedReceiver, oneshot},
    time::{Instant, sleep, sleep_until, timeout_at},
};
use zeroize::Zeroizing;

pub(super) const X_DOMAIN: &str = ".x.com";
const RELOAD_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);
/// How long `capture_responses` waits for responses still loading after the action.
const CAPTURE_GRACE: Duration = Duration::from_secs(5);

const TYPE_CHAR: &str = include_str!("type_char.js");
/// Run before the scripts of every document.
const COMPAT: &str = include_str!("compat.js");

/// `querySelectorAll` plus the optional text filter of `Sel`.
const QUERY: &str = "(root, css, text) => {
    const norm = s => (s || '').replace(/\\s+/g, ' ').trim().toLowerCase();
    const all = Array.from(root.querySelectorAll(css));
    return text == null ? all : all.filter(el => norm(el.textContent).includes(norm(text)));
}";

/// The contenteditable that a click on the element focuses. Obscura leaves this to us.
const FOCUS_EDITOR: &str = "el => {
    const editor = el.closest('[contenteditable]:not([contenteditable=\"false\"])');
    if (editor && !editor.contains(document.activeElement)) editor.focus();
}";

/// Scrolls to the element and returns the point to click, or null if it has no
/// box there or something else would receive the click.
const CLICK_POINT: &str = "el => {
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height) return null;
    const x = r.left + r.width / 2, y = r.top + r.height / 2;
    const hit = document.elementFromPoint(x, y);
    return hit && el.contains(hit) ? [x, y] : null;
}";

const FILL: &str = "(el, value) => {
    // React shadows `value` on the node itself, so use the prototype's setter.
    let proto = Object.getPrototypeOf(el), setter;
    while (proto && !(setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set)) proto = Object.getPrototypeOf(proto);
    if (!setter || !['input', 'textarea', 'select'].includes(el.localName)) throw new Error('not a form field');
    el.focus();
    setter.call(el, value);
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
}";

// An Obscura built without layout gives hidden elements a size too, hence the walk up.
const IS_VISIBLE: &str = "el => {
    for (let node = el; node instanceof Element; node = node.parentElement) {
        if (getComputedStyle(node).display === 'none') return false;
    }
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden';
}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitUntil {
    DomContentLoaded,
    Load,
}

/// A CSS selector, optionally narrowed by text (Playwright's `:has-text`):
/// case-insensitive, whitespace-normalised substring of `textContent`.
#[derive(Debug, Clone)]
pub struct Sel {
    pub css: String,
    pub text: Option<String>,
}

impl Sel {
    pub fn css(css: impl Into<String>) -> Self {
        Self {
            css: css.into(),
            text: None,
        }
    }
    pub fn text(css: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            css: css.into(),
            text: Some(text.into()),
        }
    }
}

impl From<&str> for Sel {
    fn from(css: &str) -> Self {
        Self::css(css)
    }
}

/// Body of a network response captured by `Page::capture_responses`.
pub struct ResponseBody {
    pub url: String,
    pub body: String,
}

/// A connection plus the session attached to its page.
#[derive(Clone)]
struct Session {
    cdp: Cdp,
    id: String,
}

pub struct Page {
    session: Session,
    cookie_domain: String,
    _slot: Slot,
}

/// A handle to a DOM node (CDP remote object).
pub struct Element {
    session: Session,
    object: String,
}

impl Session {
    async fn send(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.cdp.call(method, params, Some(&self.id)).await
    }

    /// Runtime.evaluate or Runtime.callFunctionOn; returns the remote object.
    async fn run(
        &self,
        method: &str,
        mut params: Value,
        by_value: bool,
    ) -> Result<Value, CdpError> {
        params["returnByValue"] = json!(by_value);
        params["awaitPromise"] = json!(true);
        params["timeout"] = json!(80_000);
        let mut reply = self.send(method, params).await?;
        if let Some(details) = reply.get("exceptionDetails") {
            let thrown = &details["exception"];
            let message = thrown["description"]
                .as_str()
                .or(thrown["value"].as_str())
                .unwrap_or("unknown exception");
            // Drop the stack: it only shows wrappers of ours.
            return Err(CdpError::Js(
                message
                    .split("\n    at ")
                    .next()
                    .unwrap_or(message)
                    .to_owned(),
            ));
        }
        Ok(reply["result"].take())
    }

    async fn evaluate<T: DeserializeOwned>(&self, expression: String) -> Result<T> {
        let mut result = self
            .run(
                "Runtime.evaluate",
                json!({ "expression": expression }),
                true,
            )
            .await?;
        from_js(result["value"].take())
    }

    /// Turns the array returned by `method` into element handles.
    async fn elements(&self, method: &str, params: Value) -> Result<Vec<Element>, CdpError> {
        let array = self.run(method, params, false).await?;
        let Some(array) = array["objectId"].as_str() else {
            return Ok(Vec::new());
        };
        let properties = self
            .send(
                "Runtime.getProperties",
                json!({ "objectId": array, "ownProperties": true }),
            )
            .await?;
        self.cdp.notify(
            "Runtime.releaseObject",
            json!({ "objectId": array }),
            Some(&self.id),
        );
        Ok(properties["result"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["value"]["objectId"].as_str())
            .map(|object| Element {
                session: self.clone(),
                object: object.to_owned(),
            })
            .collect())
    }
}

fn from_js<T: DeserializeOwned>(mut value: Value) -> Result<T> {
    restore_integers(&mut value);
    serde_json::from_value(value).context("unexpected result of a page script")
}

/// Obscura sends every number as a float (`5.0`), which serde refuses for integer types.
fn restore_integers(value: &mut Value) {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    match value {
        Value::Number(n) => {
            if let Some(f) = n
                .as_f64()
                .filter(|f| n.is_f64() && f.fract() == 0.0 && f.abs() <= MAX_SAFE)
            {
                *value = json!(f as i64);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(restore_integers),
        Value::Object(fields) => fields.values_mut().for_each(restore_integers),
        _ => {}
    }
}

/// Error for JS exceptions and closed connections; other failures (a navigation
/// destroying the context, say) may pass if retried.
fn is_final(error: &CdpError) -> bool {
    matches!(error, CdpError::Js(_) | CdpError::Closed)
}

impl Page {
    /// Opens a tab in a browser context of its own, so pages share neither cookies nor storage.
    /// The page owns `cdp`: dropping it, here on error too, closes the connection.
    pub(super) async fn open(
        cdp: Cdp,
        slot: Slot,
        cookies: Option<&SessionCookies>,
        cookie_domain: String,
    ) -> Result<Self> {
        let mut page = Self {
            session: Session {
                cdp,
                id: String::new(),
            },
            cookie_domain,
            _slot: slot,
        };
        let cdp = &page.session.cdp;
        let context = cdp
            .call("Target.createBrowserContext", json!({}), None)
            .await?["browserContextId"]
            .take();
        if let Some(SessionCookies { auth_token, ct0 }) = cookies {
            let cookie = |name, value: &str, http_only| {
                json!({
                    "name": name, "value": value, "domain": page.cookie_domain, "path": "/",
                    // Test servers speak plain HTTP.
                    "secure": page.cookie_domain == X_DOMAIN, "httpOnly": http_only,
                })
            };
            let cookies = [
                cookie("auth_token", auth_token, true),
                cookie("ct0", ct0, false),
            ];
            cdp.call(
                "Storage.setCookies",
                json!({ "cookies": cookies, "browserContextId": context }),
                None,
            )
            .await?;
        }
        let params = json!({ "url": "about:blank", "browserContextId": context });
        let target = cdp.call("Target.createTarget", params, None).await?["targetId"].take();
        let params = json!({ "targetId": target, "flatten": true });
        let attached = cdp.call("Target.attachToTarget", params, None).await?;
        page.session.id = attached["sessionId"]
            .as_str()
            .context("no sessionId")?
            .to_owned();
        page.session.send("Page.enable", json!({})).await?;
        page.session
            .send("Page.setLifecycleEventsEnabled", json!({ "enabled": true }))
            .await?;
        page.session.send("Network.enable", json!({})).await?;
        page.session
            .send(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": COMPAT }),
            )
            .await?;
        Ok(page)
    }

    /// The session cookies as they are now (X renews `ct0`); `None` if either is gone.
    pub async fn session_cookies(&self) -> Result<Option<SessionCookies>> {
        let mut reply = self
            .session
            .send("Network.getAllCookies", json!({}))
            .await?;
        let domain = self.cookie_domain.trim_start_matches('.');
        let mut take = |name: &str| {
            let cookie = reply["cookies"].as_array_mut()?.iter_mut().find(|c| {
                c["name"] == name
                    && c["domain"]
                        .as_str()
                        .is_some_and(|d| d.trim_start_matches('.') == domain)
            })?;
            match cookie["value"].take() {
                Value::String(value) if !value.is_empty() => Some(Zeroizing::new(value)),
                _ => None,
            }
        };
        let (auth_token, ct0) = (take("auth_token"), take("ct0"));
        Ok(auth_token
            .zip(ct0)
            .map(|(auth_token, ct0)| SessionCookies { auth_token, ct0 }))
    }

    pub async fn goto(&self, url: &str, wait: WaitUntil, timeout: Duration) -> Result<()> {
        let until = if wait == WaitUntil::Load {
            "load"
        } else {
            "domcontentloaded"
        };
        self.navigate(
            "Page.navigate",
            json!({ "url": url, "waitUntil": until }),
            wait,
            timeout,
        )
        .await
        .with_context(|| format!("cannot open {url}"))
    }

    pub async fn reload(&self) -> Result<()> {
        self.navigate("Page.reload", json!({}), WaitUntil::Load, RELOAD_TIMEOUT)
            .await
            .context("cannot reload")
    }

    async fn navigate(
        &self,
        method: &str,
        params: Value,
        wait: WaitUntil,
        timeout: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let events = self.session.cdp.subscribe();
        let work = async {
            let reply = self.session.send(method, params).await?;
            if let Some(error) = reply["errorText"].as_str().filter(|e| !e.is_empty()) {
                bail!("{error}");
            }
            wait_loaded(events, &reply, wait).await
        };
        match timeout_at(deadline, work).await {
            Ok(result) => result,
            Err(_) => {
                self.session
                    .cdp
                    .notify("Page.stopLoading", json!({}), Some(&self.session.id));
                bail!("not loaded after {} s", timeout.as_secs_f32())
            }
        }
    }

    pub async fn url(&self) -> Result<String> {
        self.session.evaluate("location.href".into()).await
    }

    pub async fn title(&self) -> Result<String> {
        self.session.evaluate("document.title".into()).await
    }

    /// Calls `function` (JS source of a function, may be async) with one JSON argument.
    pub async fn call<T: DeserializeOwned>(&self, function: &str, arg: Value) -> Result<T> {
        self.session.evaluate(format!("({function})({arg})")).await
    }

    /// First match, or `None`. Never waits.
    pub async fn find(&self, sel: impl Into<Sel>) -> Result<Option<Element>> {
        Ok(self.query(&sel.into(), true).await?.pop())
    }

    pub async fn find_all(&self, sel: impl Into<Sel>) -> Result<Vec<Element>> {
        Ok(self.query(&sel.into(), false).await?)
    }

    async fn query(&self, sel: &Sel, first: bool) -> Result<Vec<Element>, CdpError> {
        let Sel { css, text } = sel;
        let first = if first { ".slice(0, 1)" } else { "" };
        let expression = format!(
            "({QUERY})(document, {}, {}){first}",
            json!(css),
            json!(text)
        );
        self.session
            .elements("Runtime.evaluate", json!({ "expression": expression }))
            .await
    }

    /// First match among several selectors, tried in order. Never waits.
    pub async fn find_first(&self, sels: &[Sel]) -> Result<Option<Element>> {
        for sel in sels {
            if let Some(element) = self.query(sel, true).await?.pop() {
                return Ok(Some(element));
            }
        }
        Ok(None)
    }

    /// Polls until an attached match exists; error on timeout.
    pub async fn wait_for(&self, sel: impl Into<Sel>, timeout: Duration) -> Result<Element> {
        let sel = sel.into();
        let deadline = Instant::now() + timeout;
        let mut last_error = None;
        let search = async {
            loop {
                match self.query(&sel, true).await {
                    Ok(mut found) => {
                        last_error = None;
                        if let Some(element) = found.pop() {
                            return Ok(element);
                        }
                    }
                    Err(e) if is_final(&e) => return Err(e),
                    Err(e) => last_error = Some(e),
                }
                sleep(POLL).await;
            }
        };
        if let Ok(found) = timeout_at(deadline, search).await {
            return Ok(found?);
        }
        let text = sel
            .text
            .map(|t| format!(" with text {t:?}"))
            .unwrap_or_default();
        let message = format!(
            "{}{text} not found after {} s",
            sel.css,
            timeout.as_secs_f32()
        );
        Err(match last_error {
            Some(e) => anyhow::Error::new(e).context(message),
            None => anyhow!(message),
        })
    }

    /// Keys: `Enter`, `Escape`, `Backspace`, a single character, or a combo such as `Control+Enter`.
    pub async fn press(&self, key: &str) -> Result<()> {
        let (modifiers, key) = parse_key(key)?;
        let mut chars = key.chars();
        let single = chars.next().filter(|_| chars.next().is_none());
        if let Some(c) = single
            && modifiers & !SHIFT == 0
            && self.focus_is_editable().await?
        {
            return self.type_in_editor(c).await;
        }
        self.press_native(key, single, modifiers).await
    }

    /// Obscura edits `<input>` and `<textarea>` itself; elsewhere this only sends the events.
    async fn press_native(&self, key: &str, single: Option<char>, modifiers: u8) -> Result<()> {
        let (code, virtual_key) = match (key, single) {
            (_, Some(c)) if c.is_ascii_alphabetic() => (
                format!("Key{}", c.to_ascii_uppercase()),
                c.to_ascii_uppercase() as u32,
            ),
            (_, Some(c)) if c.is_ascii_digit() => (format!("Digit{c}"), c as u32),
            (_, Some(' ')) => ("Space".into(), 32),
            (_, Some(_)) => (String::new(), 0),
            _ => (
                key.to_owned(),
                virtual_key(key).with_context(|| format!("unknown key {key:?}"))?,
            ),
        };
        let mut params = json!({
            "type": "keyDown", "key": key, "code": code,
            "windowsVirtualKeyCode": virtual_key, "modifiers": modifiers,
        });
        if single.is_some() && modifiers & !SHIFT == 0 {
            params["text"] = json!(key);
        }
        self.session
            .send("Input.dispatchKeyEvent", params.clone())
            .await?;
        params["type"] = json!("keyUp");
        self.session.send("Input.dispatchKeyEvent", params).await?;
        Ok(())
    }

    /// Whether the focus is in a contenteditable. An error if nothing can take text.
    async fn focus_is_editable(&self) -> Result<bool> {
        let script = "(() => {
            const el = document.activeElement;
            return !!el && !['input', 'textarea'].includes(el.localName)
                && !!el.closest('[contenteditable]:not([contenteditable=\"false\"])');
        })()";
        self.session.evaluate(script.into()).await
    }

    async fn type_in_editor(&self, c: char) -> Result<()> {
        self.call(TYPE_CHAR, json!(c)).await
    }

    /// Types into the focused element, newlines included; must work in X's Draft.js composer.
    pub async fn type_text(&self, text: &str, delay: Duration) -> Result<()> {
        let in_editor = self.focus_is_editable().await?;
        if !in_editor {
            let field: bool = self
                .session
                .evaluate(
                    "['input', 'textarea'].includes(document.activeElement?.localName)".into(),
                )
                .await?;
            if !field {
                bail!("no text field has the focus");
            }
        }
        for c in text.chars().filter(|c| *c != '\r') {
            if in_editor {
                self.type_in_editor(c).await?;
            } else if c == '\n' {
                self.press_native("Enter", None, 0).await?;
            } else {
                self.press_native(c.encode_utf8(&mut [0; 4]), Some(c), 0)
                    .await?;
            }
            if !delay.is_zero() {
                sleep(delay).await;
            }
        }
        Ok(())
    }

    pub async fn scroll_by(&self, dy: i32) -> Result<()> {
        self.call("dy => { window.scrollBy(0, dy); }", json!(dy))
            .await
    }

    /// Runs `action`, then returns bodies of responses whose URL contains any of `url_parts`.
    pub async fn capture_responses<F>(
        &self,
        url_parts: &[&str],
        action: F,
    ) -> Result<Vec<ResponseBody>>
    where
        F: Future<Output = Result<()>>,
    {
        let events = self.session.cdp.subscribe();
        let (done, finished) = oneshot::channel();
        let run = async {
            let result = action.await;
            // A round trip delivers the events Obscura still holds.
            let _ = self.session.evaluate::<Value>("0".into()).await;
            let _ = done.send(result.is_ok());
            result
        };
        // Bodies are read while the action runs: a navigation would discard them.
        let (result, bodies) = tokio::join!(run, self.collect_bodies(url_parts, events, finished));
        result.map(|()| bodies)
    }

    async fn collect_bodies(
        &self,
        url_parts: &[&str],
        mut events: UnboundedReceiver<Event>,
        mut finished: oneshot::Receiver<bool>,
    ) -> Vec<ResponseBody> {
        let parts: Vec<String> = url_parts.iter().map(|p| p.to_ascii_lowercase()).collect();
        let mut bodies = Vec::new();
        let mut loading: HashMap<String, String> = HashMap::new();
        let mut deadline = None;
        while deadline.is_none() || !loading.is_empty() || bodies.is_empty() {
            // Also checked here: a page that never stops talking would win the `select` below.
            if deadline.is_some_and(|at| Instant::now() >= at) {
                break;
            }
            let event = tokio::select! {
                biased;
                event = events.recv() => event,
                succeeded = &mut finished, if deadline.is_none() => {
                    // The bodies of a failed action are thrown away: nothing to wait for.
                    if !succeeded.unwrap_or(false) {
                        break;
                    }
                    deadline = Some(Instant::now() + CAPTURE_GRACE);
                    continue;
                }
                _ = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => break,
            };
            let Some(Event { method, params }) = event else {
                break;
            };
            let Some(id) = params["requestId"].as_str() else {
                continue;
            };
            match method.as_str() {
                "Network.requestWillBeSent" | "Network.responseReceived" => {
                    let url = params["response"]["url"]
                        .as_str()
                        .or(params["request"]["url"].as_str())
                        .unwrap_or("");
                    if method == "Network.requestWillBeSent"
                        && params["request"]["method"].as_str() == Some("POST")
                    {
                        let path = url.split('?').next().unwrap_or(url);
                        tracing::debug!(path, "requête POST vers X");
                    }
                    if let Some(status) = params["response"]["status"].as_u64() {
                        // Without the query, which can carry what was searched for.
                        let path = url.split('?').next().unwrap_or(url);
                        if status >= 400
                            || path.contains("/i/api/")
                            || path.contains("/graphql/")
                            || path.contains("api.x.com")
                        {
                            tracing::debug!(status, path, "réponse de X");
                        }
                    }
                    let lower = url.to_ascii_lowercase();
                    if parts.iter().any(|part| lower.contains(part)) {
                        loading.insert(id.to_owned(), url.to_owned());
                    }
                }
                "Network.loadingFailed" => {
                    loading.remove(id);
                }
                "Network.loadingFinished" => {
                    let Some(url) = loading.remove(id) else {
                        continue;
                    };
                    match self.response_body(id).await {
                        Ok(body) => bodies.push(ResponseBody { url, body }),
                        Err(e) => tracing::warn!("response body lost: {e:#}"),
                    }
                }
                _ => {}
            }
        }
        bodies
    }

    async fn response_body(&self, request: &str) -> Result<String> {
        let mut reply = self
            .session
            .send("Network.getResponseBody", json!({ "requestId": request }))
            .await?;
        let Value::String(body) = reply["body"].take() else {
            bail!("no body")
        };
        if reply["base64Encoded"] == true {
            return Ok(String::from_utf8_lossy(&BASE64_STANDARD.decode(body)?).into_owned());
        }
        Ok(body)
    }

    pub async fn screenshot(&self, path: &Path) -> Result<()> {
        let reply = self
            .session
            .send("Page.captureScreenshot", json!({ "format": "png" }))
            .await?;
        let png = BASE64_STANDARD.decode(reply["data"].as_str().context("no screenshot data")?)?;
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::write(path, png)
            .await
            .with_context(|| format!("cannot write {}", path.display()))
    }

    pub async fn close(self) {
        // Closing the connection closes its page.
        self.session.cdp.close_and_wait().await;
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.session.cdp.close();
    }
}

/// Waits for the document of a navigation reply, or for the one it redirects to by script.
async fn wait_loaded(
    mut events: UnboundedReceiver<Event>,
    reply: &Value,
    wait: WaitUntil,
) -> Result<()> {
    let Some(frame) = reply["frameId"].as_str() else {
        return Ok(());
    };
    let mut loader = reply["loaderId"].clone();
    let mut committed = false;
    let phase = if wait == WaitUntil::Load {
        "load"
    } else {
        "DOMContentLoaded"
    };
    while let Some(Event { method, params }) = events.recv().await {
        match method.as_str() {
            "Page.frameNavigated" if params["frame"]["id"] == frame => {
                let current = &params["frame"]["loaderId"];
                if *current == loader {
                    committed = true;
                } else if committed {
                    loader = current.clone();
                }
            }
            "Page.lifecycleEvent"
                if params["frameId"] == frame
                    && params["loaderId"] == loader
                    && params["name"] == phase =>
            {
                return Ok(());
            }
            _ => {}
        }
    }
    Err(CdpError::Closed.into())
}

const SHIFT: u8 = 8;

/// Splits `Control+Enter` into CDP modifier bits and the key.
fn parse_key(combo: &str) -> Result<(u8, &str)> {
    let mut modifiers = 0;
    let mut key = combo;
    // `+` alone is a key, so a separator needs something after it.
    while let Some((prefix, rest)) = key
        .split_once('+')
        .filter(|(p, r)| !p.is_empty() && !r.is_empty())
    {
        modifiers |= match prefix {
            "Alt" => 1,
            "Control" => 2,
            "Meta" => 4,
            "Shift" => SHIFT,
            _ => bail!("unknown modifier {prefix:?} in {combo:?}"),
        };
        key = rest;
    }
    Ok((modifiers, key))
}

fn virtual_key(key: &str) -> Option<u32> {
    Some(match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Escape" => 27,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Delete" => 46,
        _ => return None,
    })
}

impl Element {
    /// `function` is called as `function(el, ...args)`.
    fn call_params(&self, function: &str, args: &[Value]) -> Value {
        let declaration = format!(
            "function(...args) {{
                if (!this.isConnected) throw new Error('stale element: no longer in the page');
                return ({function})(this, ...args);
            }}"
        );
        let arguments: Vec<_> = args.iter().map(|value| json!({ "value": value })).collect();
        json!({ "objectId": self.object, "functionDeclaration": declaration, "arguments": arguments })
    }

    /// Scrolls into view and clicks once. Falls back to `el.click()` only if no mouse event was sent.
    pub async fn click(&self) -> Result<()> {
        // Looked up first: the click may remove the element or leave the page.
        let editable: bool = self
            .call("el => !!el.closest('[contenteditable]')", Value::Null)
            .await?;
        self.click_once().await?;
        if editable {
            self.call::<()>(FOCUS_EDITOR, Value::Null).await?;
        }
        Ok(())
    }

    async fn click_once(&self) -> Result<()> {
        let Some((x, y)) = self
            .call::<Option<(f64, f64)>>(CLICK_POINT, Value::Null)
            .await?
        else {
            return self.call("el => { el.click(); }", Value::Null).await;
        };
        for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
            let button = if kind == "mouseMoved" { "none" } else { "left" };
            let params = json!({
                "type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": 1,
            });
            self.session
                .send("Input.dispatchMouseEvent", params)
                .await?;
        }
        Ok(())
    }

    pub async fn text(&self) -> Result<String> {
        self.call("el => el.textContent || ''", Value::Null).await
    }

    pub async fn attr(&self, name: &str) -> Result<Option<String>> {
        self.call("(el, name) => el.getAttribute(name)", json!(name))
            .await
    }

    pub async fn is_visible(&self) -> Result<bool> {
        self.call(IS_VISIBLE, Value::Null).await
    }

    /// False if `disabled` or `aria-disabled="true"`.
    pub async fn is_enabled(&self) -> Result<bool> {
        self.call(
            "el => !el.disabled && el.getAttribute('aria-disabled') !== 'true'",
            Value::Null,
        )
        .await
    }

    /// Matches inside this element.
    pub async fn find_all(&self, sel: impl Into<Sel>) -> Result<Vec<Element>> {
        let Sel { css, text } = sel.into();
        let params = self.call_params(QUERY, &[json!(css), json!(text)]);
        Ok(self
            .session
            .elements("Runtime.callFunctionOn", params)
            .await?)
    }

    /// Replaces an input's value in a way React notices (native setter + input/change events).
    pub async fn fill(&self, value: &str) -> Result<()> {
        self.call(FILL, json!(value)).await
    }

    /// Sets files on an `<input type=file>`.
    pub async fn set_files(&self, paths: &[&Path]) -> Result<()> {
        // Obscura resolves relative paths against its own working directory.
        let files = paths
            .iter()
            .map(|path| {
                let path = std::path::absolute(path)?;
                Ok(path
                    .to_str()
                    .context("file path is not valid Unicode")?
                    .to_owned())
            })
            .collect::<Result<Vec<_>>>()?;
        self.call::<()>("() => {}", Value::Null).await?; // reports a stale element clearly
        self.session
            .send(
                "DOM.setFileInputFiles",
                json!({ "objectId": self.object, "files": files }),
            )
            .await?;
        Ok(())
    }

    /// Calls `function(el, arg)`.
    pub async fn call<T: DeserializeOwned>(&self, function: &str, arg: Value) -> Result<T> {
        let params = self.call_params(function, &[arg]);
        let mut result = self
            .session
            .run("Runtime.callFunctionOn", params, true)
            .await?;
        from_js(result["value"].take())
    }
}

impl Drop for Element {
    fn drop(&mut self) {
        self.session.cdp.notify(
            "Runtime.releaseObject",
            json!({ "objectId": self.object }),
            Some(&self.session.id),
        );
    }
}
