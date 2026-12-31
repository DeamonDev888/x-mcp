//! Runs the browser layer against the real Obscura and a local web server.
use axum::{
    Router,
    http::{HeaderMap, header},
    response::{AppendHeaders, Html},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::net::TcpListener;
use x_mcp::{
    auth::SessionCookies,
    browser::{Browser, Origin, Page, Sel, StealthBuild, WaitUntil},
    config::BrowserConfig,
};

const NO_DELAY: Duration = Duration::ZERO;

const MAIN: &str = r#"<!doctype html><title>Main page</title>
<div class=item>First   item</div><div class=item>Second <b>Item</b></div>
<button id=count onclick="window.clicks=(window.clicks||0)+1">Count</button>
<div style="height:3000px"></div>
<button id=far onclick="window.farClicks=(window.farClicks||0)+1">Far</button>
<div style="position:relative;width:100px;height:40px">
  <button id=covered style="width:100px;height:40px" onclick="window.coveredClicks=(window.coveredClicks||0)+1">Covered</button>
  <div style="position:absolute;inset:0;z-index:2"></div></div>
<button id=off disabled>Off</button><button id=aria aria-disabled=true>Aria</button>
<div id=hidden style="display:none">hidden</div>
<input id=name><textarea id=area></textarea>
<div id=plain contenteditable=true></div>
<input id=file type=file multiple>
<a id=link href="/late">late</a>
<script>
  window.log = [];
  for (const type of ['input', 'change']) document.querySelector('#name').addEventListener(type, () => log.push(type));
  document.querySelector('#file').addEventListener('change', async e =>
    window.files = await Promise.all([...e.target.files].map(async f => [f.name, f.type, await f.text()])));
</script>"#;

const LATE: &str = r#"<!doctype html><title>Late</title><script>
  setTimeout(() => document.body.insertAdjacentHTML('beforeend', '<p id=late>here</p>'), 700)</script>"#;

/// Follows what React and Draft.js do: the character comes from `keypress`; at
/// the start of a line the editor cancels it and renders by itself, elsewhere
/// it lets the browser insert and compares the DOM with its model on `input`.
/// Enter is handled, and cancelled, on `keydown`.
const DRAFT: &str = r#"<!doctype html><title>Draft</title>
<div id=root><div id=editor contenteditable=true></div></div><button id=post disabled>Post</button>
<script>
  const root = document.querySelector('#root'), editor = document.querySelector('#editor');
  const lines = window.lines = [''];
  window.conflicts = 0;
  // X's shortcuts: "n" opens a new post unless the target says it is editable.
  addEventListener('keydown', e => { if (e.key === 'n' && !e.target.isContentEditable) e.preventDefault(); });
  const render = () => {
    editor.innerHTML = lines.map(l => l ? '<div><span></span></div>' : '<div><span><br></span></div>').join('');
    const spans = editor.querySelectorAll('span');
    lines.forEach((l, i) => { if (l) spans[i].textContent = l; });
    const last = spans[lines.length - 1].firstChild;
    if (last.nodeType === 3) getSelection().collapse(last, last.length); else getSelection().collapse(last.parentNode, 0);
    document.querySelector('#post').disabled = !lines.join('');
  };
  render();
  root.addEventListener('keydown', e => {
    if (e.which === 13) { e.preventDefault(); lines.push(''); setTimeout(render, 0); }
  });
  root.addEventListener('keypress', e => {
    const chars = e.char && e.char.length > 1 ? e.char : String.fromCharCode(e.which);
    const atStart = !lines.at(-1);
    lines[lines.length - 1] += chars;
    if (atStart) { e.preventDefault(); setTimeout(render, 0); }
  });
  root.addEventListener('input', () => {
    if (getSelection().anchorNode.textContent !== lines.at(-1)) conflicts++;
  });
</script>"#;

const BROKEN: &str = r#"<!doctype html><title>Broken</title>
<script>window.seen = []; const error = console.error; console.error = (...a) => { seen.push(a); error(...a) }</script>
<script>xmcpUndefinedThing()</script>
<script>setTimeout(() => { throw new Error('boom at https://x.com/p?auth_token=hunter2') }, 10)</script>
<script>Promise.reject(new TypeError('xmcp.rejected is not a function'))</script>"#;

async fn serve() -> String {
    let echo = |headers: HeaderMap| async move {
        headers
            .get(header::COOKIE)
            .and_then(|c| c.to_str().ok())
            .unwrap_or("none")
            .to_owned()
    };
    let app = Router::new()
        .route("/", get(Html(MAIN)))
        .route("/late", get(Html(LATE)))
        .route("/draft", get(Html(DRAFT)))
        .route("/broken", get(Html(BROKEN)))
        .route("/cookies", get(echo))
        .route(
            "/rotate",
            get(|| async {
                (
                    AppendHeaders([(header::SET_COOKIE, "ct0=renewed; Path=/")]),
                    "ok",
                )
            }),
        )
        .route(
            "/expire",
            get(|| async {
                (
                    AppendHeaders([(header::SET_COOKIE, "auth_token=; Path=/; Max-Age=0")]),
                    "ok",
                )
            }),
        )
        .route(
            "/redirect",
            get(Html("<script>location.replace('/late')</script>")),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(20)).await;
                "slow"
            }),
        )
        .route(
            "/api/data",
            post(|body: String| async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                axum::Json(json!({ "echo": body, "accent": "é" }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// `None`, with a message, when Obscura is not installed.
fn browser(max_pages: usize) -> Option<Browser> {
    build_browser(max_pages, Duration::ZERO, 0)
}

fn build_browser(max_pages: usize, idle_timeout: Duration, max_memory_mb: u64) -> Option<Browser> {
    let default = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/vendor/obscura-v0.3.0-stealth/obscura.exe"
    );
    let obscura_path =
        std::env::var_os("OBSCURA_PATH").map_or_else(|| default.into(), PathBuf::from);
    if !obscura_path.is_file() {
        eprintln!("skipped: no Obscura at {}", obscura_path.display());
        return None;
    }
    let mut browser = Browser::new(BrowserConfig {
        obscura_path,
        proxy: None,
        max_pages,
        idle_timeout,
        max_memory_mb,
        failure_dir: std::env::temp_dir(),
        allow_private_network: true,
    });
    browser.set_cookie_domain("127.0.0.1");
    Some(browser)
}

async fn open(browser: &Browser, url: &str) -> Page {
    let page = browser.new_page(None).await.unwrap();
    page.goto(url, WaitUntil::Load, Duration::from_secs(20))
        .await
        .unwrap();
    page
}

async fn js(page: &Page, expression: &str) -> Value {
    page.call(&format!("() => ({expression})"), Value::Null)
        .await
        .unwrap()
}

fn session(auth_token: &str, ct0: &str) -> SessionCookies {
    SessionCookies {
        auth_token: auth_token.to_owned().into(),
        ct0: ct0.to_owned().into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn navigation_and_queries() {
    let Some(browser) = browser(2) else { return };
    let base = serve().await;
    let page = open(&browser, &base).await;
    assert_eq!(page.title().await.unwrap(), "Main page");
    assert_eq!(page.url().await.unwrap(), format!("{base}/"));

    assert_eq!(page.find_all(".item").await.unwrap().len(), 2);
    let second = page
        .find(Sel::text(".item", "second  ITEM"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.text().await.unwrap(), "Second Item");
    assert_eq!(second.find_all("b").await.unwrap().len(), 1);
    assert_eq!(second.attr("class").await.unwrap().as_deref(), Some("item"));
    assert_eq!(second.attr("nope").await.unwrap(), None);
    assert!(second.is_visible().await.unwrap());
    assert!(
        page.find(Sel::text(".item", "third"))
            .await
            .unwrap()
            .is_none()
    );
    let first = page
        .find_first(&["#nope".into(), "#count".into()])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.text().await.unwrap(), "Count");
    assert!(
        !page
            .find("#hidden")
            .await
            .unwrap()
            .unwrap()
            .is_visible()
            .await
            .unwrap()
    );
    for (id, enabled) in [("#count", true), ("#off", false), ("#aria", false)] {
        assert_eq!(
            page.find(id)
                .await
                .unwrap()
                .unwrap()
                .is_enabled()
                .await
                .unwrap(),
            enabled,
            "{id}"
        );
    }

    let sum: i32 = page
        .call("async ({ a, b }) => a + b", json!({ "a": 2, "b": 3 }))
        .await
        .unwrap();
    assert_eq!(sum, 5);
    let error = page
        .call::<()>("() => { throw new TypeError('boom') }", Value::Null)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("boom"), "{error:#}");
    // Obscura 0.3.0 returns an empty list for invalid CSS selectors instead of throwing, so force a JS
    // exception in querySelectorAll to verify `wait_for` stops immediately instead of polling 5 s.
    page.call::<()>("() => { window._qsa = document.querySelectorAll; document.querySelectorAll = () => { throw new SyntaxError('bad selector') }; }", Value::Null).await.unwrap();
    let started = Instant::now();
    let error = page
        .wait_for(".item", Duration::from_secs(5))
        .await
        .err()
        .unwrap();
    assert!(!format!("{error:#}").contains("not found"), "{error:#}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "wait_for did not fail fast: {:?}",
        started.elapsed()
    );
    page.call::<()>(
        "() => { document.querySelectorAll = window._qsa; delete window._qsa; }",
        Value::Null,
    )
    .await
    .unwrap();

    page.scroll_by(500).await.unwrap();
    assert_eq!(js(&page, "scrollY").await.as_f64(), Some(500.0));

    page.goto(
        &format!("{base}/late"),
        WaitUntil::DomContentLoaded,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    let late = page
        .wait_for("#late", Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(late.text().await.unwrap(), "here");
    // A handle of a replaced document, or of a removed node, is an error.
    assert!(second.text().await.is_err());
    js(&page, "document.querySelector('#late').remove()").await;
    let error = late.click().await.unwrap_err();
    assert!(error.to_string().contains("stale"), "{error:#}");
    let started = Instant::now();
    let error = page
        .wait_for("#late", Duration::from_millis(400))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("not found"), "{error:#}");
    assert!(started.elapsed() < Duration::from_secs(3));

    page.reload().await.unwrap();
    page.wait_for("#late", Duration::from_secs(5))
        .await
        .unwrap();
    page.goto(
        &format!("{base}/redirect"),
        WaitUntil::Load,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    page.wait_for("#late", Duration::from_secs(5))
        .await
        .unwrap();

    let error = page
        .goto(
            &format!("{base}/slow"),
            WaitUntil::Load,
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("not loaded"), "{error:#}");
    page.goto(&base, WaitUntil::Load, Duration::from_secs(20))
        .await
        .unwrap();
    assert!(
        page.goto(
            "http://127.0.0.1:1/",
            WaitUntil::Load,
            Duration::from_secs(20)
        )
        .await
        .is_err()
    );
    browser.close().await;
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn clicks_reach_the_page_once() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    let page = open(&browser, &base).await;
    for (id, counter) in [
        ("#count", "clicks"),
        ("#far", "farClicks"),
        ("#covered", "coveredClicks"),
    ] {
        page.find(id).await.unwrap().unwrap().click().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            js(&page, &format!("window.{counter}")).await.as_f64(),
            Some(1.0),
            "{id}"
        );
    }
    page.find("#link")
        .await
        .unwrap()
        .unwrap()
        .click()
        .await
        .unwrap();
    page.wait_for("#late", Duration::from_secs(10))
        .await
        .unwrap();
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_and_forms() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    let page = open(&browser, &base).await;
    assert!(
        page.type_text("x", NO_DELAY).await.is_err(),
        "nothing has the focus"
    );

    let name = page.find("#name").await.unwrap().unwrap();
    name.click().await.unwrap();
    page.type_text("Zoé +1 👍", NO_DELAY).await.unwrap();
    assert_eq!(
        js(&page, "document.querySelector('#name').value").await,
        "Zoé +1 👍"
    );
    page.press("Backspace").await.unwrap();
    page.press("!").await.unwrap();
    assert_eq!(
        js(&page, "document.querySelector('#name').value").await,
        "Zoé +1 !"
    );
    js(&page, "log.length = 0").await;
    name.fill("replaced").await.unwrap();
    assert_eq!(
        js(&page, "[document.querySelector('#name').value, log]").await,
        json!(["replaced", ["input", "change"]])
    );
    assert!(
        page.find("#count")
            .await
            .unwrap()
            .unwrap()
            .fill("x")
            .await
            .is_err()
    );

    page.find("#area")
        .await
        .unwrap()
        .unwrap()
        .click()
        .await
        .unwrap();
    page.type_text("a\nb", NO_DELAY).await.unwrap();
    assert_eq!(
        js(&page, "document.querySelector('#area').value").await,
        "a\nb"
    );

    page.find("#plain")
        .await
        .unwrap()
        .unwrap()
        .click()
        .await
        .unwrap();
    page.type_text("un 👍\ndeux", NO_DELAY).await.unwrap();
    assert_eq!(
        js(&page, "document.querySelector('#plain').innerHTML").await,
        "un 👍<br>deux"
    );

    page.call::<()>(
        "() => { document.addEventListener('keydown', e => window.combo = [e.key, e.ctrlKey]) }",
        Value::Null,
    )
    .await
    .unwrap();
    page.press("Control+Enter").await.unwrap();
    assert_eq!(js(&page, "combo").await, json!(["Enter", true]));
    assert!(page.press("Hyper+x").await.is_err());
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_in_a_draft_like_editor() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    let page = open(&browser, &format!("{base}/draft")).await;
    page.find("#editor")
        .await
        .unwrap()
        .unwrap()
        .click()
        .await
        .unwrap();
    let text = "Bonjour à tous, 👍 @bob #rust\n\nhttps://example.com/?a=1&b=2";
    let started = Instant::now();
    page.type_text(text, Duration::from_millis(2))
        .await
        .unwrap();
    eprintln!(
        "{} characters in {:?}",
        text.chars().count(),
        started.elapsed()
    );
    assert_eq!(js(&page, "lines.join('\\n')").await, text);
    let shown =
        "[...document.querySelectorAll('#editor > div')].map(d => d.textContent).join('\\n')";
    assert_eq!(js(&page, shown).await, text);
    assert_eq!(js(&page, "conflicts").await.as_f64(), Some(0.0));
    assert!(
        page.find("#post")
            .await
            .unwrap()
            .unwrap()
            .is_enabled()
            .await
            .unwrap()
    );
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_responses_and_screenshot() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    let page = open(&browser, &base).await;
    let dir = std::env::temp_dir().join(format!("x-mcp-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let (a, b) = (dir.join("été 1.png"), dir.join("b.txt"));
    std::fs::write(&a, "one").unwrap();
    std::fs::write(&b, "two").unwrap();
    let input = page.find("#file").await.unwrap().unwrap();
    input.set_files(&[&a, &b]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        js(&page, "files").await,
        json!([
            ["été 1.png", "image/png", "one"],
            ["b.txt", "text/plain", "two"]
        ])
    );
    assert!(input.set_files(&[&dir.join("missing")]).await.is_err());
    assert!(
        page.find("#name")
            .await
            .unwrap()
            .unwrap()
            .set_files(&[&a])
            .await
            .is_err()
    );

    // The action ends before the response arrives.
    let bodies = page
        .capture_responses(&["/api/data"], async {
            page.call::<()>(
                "() => { fetch('/api/data', { method: 'POST', body: 'hi' }); fetch('/cookies') }",
                Value::Null,
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].url.ends_with("/api/data"));
    assert_eq!(
        serde_json::from_str::<Value>(&bodies[0].body).unwrap(),
        json!({ "echo": "hi", "accent": "é" })
    );
    // Also when the action navigates.
    let late = format!("{base}/late");
    let action = page.goto(&late, WaitUntil::Load, Duration::from_secs(20));
    assert_eq!(
        page.capture_responses(&["/late"], action)
            .await
            .unwrap()
            .len(),
        1
    );
    let started = Instant::now();
    assert!(
        page.capture_responses(&["/"], async { anyhow::bail!("action failed") })
            .await
            .is_err()
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "waited for the responses of a failed action"
    );

    let shot = dir.join("new").join("shot.png");
    // An Obscura built without its "render" feature cannot take screenshots.
    if page.screenshot(&shot).await.is_ok() {
        assert!(std::fs::read(&shot).unwrap().starts_with(b"\x89PNG"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_are_isolated() {
    let Some(browser) = browser(4) else { return };
    let base = serve().await;
    let (one, two) = (session("tok-1", "csrf-1"), session("tok-2", "csrf-2"));
    let (a, b) =
        tokio::try_join!(browser.new_page(Some(&one)), browser.new_page(Some(&two))).unwrap();
    let anonymous = browser.new_page(None).await.unwrap();
    let cookies = async |page: &Page| {
        page.goto(
            &format!("{base}/cookies"),
            WaitUntil::Load,
            Duration::from_secs(20),
        )
        .await
        .unwrap();
        js(page, "document.body.textContent")
            .await
            .as_str()
            .unwrap()
            .to_owned()
    };
    for (page, token, ct0) in [(&a, "tok-1", "csrf-1"), (&b, "tok-2", "csrf-2")] {
        let sent = cookies(page).await;
        assert!(
            sent.contains(&format!("auth_token={token}")) && sent.contains(&format!("ct0={ct0}")),
            "{sent}"
        );
        // auth_token is httpOnly.
        assert_eq!(js(page, "document.cookie").await, format!("ct0={ct0}"));
    }
    assert_eq!(cookies(&anonymous).await, "none");
    assert!(anonymous.session_cookies().await.unwrap().is_none());
    assert!(a.session_cookies().await.unwrap() == Some(one.clone()));

    a.goto(
        &format!("{base}/rotate"),
        WaitUntil::Load,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert!(a.session_cookies().await.unwrap() == Some(session("tok-1", "renewed")));
    assert!(b.session_cookies().await.unwrap() == Some(two));
    a.goto(
        &format!("{base}/expire"),
        WaitUntil::Load,
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert!(a.session_cookies().await.unwrap().is_none());

    // Nothing is left for pages opened after a signed-in one was closed.
    js(&b, "localStorage.setItem('k', 'v')").await;
    a.close().await;
    b.close().await;
    let later = browser.new_page(None).await.unwrap();
    assert_eq!(cookies(&later).await, "none");
    assert_eq!(js(&later, "localStorage.getItem('k')").await, Value::Null);
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn javascript_errors_are_reported() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    let page = open(&browser, &format!("{base}/broken")).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let diagnostics = loop {
        let found = browser.diagnostics().await;
        if found.recent_js_errors.len() >= 3 || Instant::now() > deadline {
            break found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let errors = format!("{:?}", diagnostics.recent_js_errors);
    for expected in [
        "xmcpUndefinedThing",
        "boom",
        "Unhandled rejection: TypeError",
    ] {
        assert!(errors.contains(expected), "{expected} : {errors}");
    }
    assert!(!errors.contains("hunter2"), "{errors}");
    for missing in ["xmcpUndefinedThing", "xmcp.rejected"] {
        assert!(diagnostics.missing_apis.iter().any(|m| m == missing));
    }
    assert!(diagnostics.stealth.requested);
    assert!(diagnostics.obscura_version.unwrap().starts_with("obscura "));
    if std::env::var_os("OBSCURA_PATH").is_none() {
        assert_eq!(diagnostics.stealth.build, StealthBuild::Full);
    }
    // The rejection is reported without the page's own console wrapper seeing it.
    let seen = js(&page, "seen.map(String).join()").await.to_string();
    assert!(!seen.contains("Unhandled rejection"), "{seen}");
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn slots_and_restart() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    assert_eq!(browser.pid().await, None, "started too early");
    let page = open(&browser, &base).await;
    let blocked = tokio::time::timeout(Duration::from_millis(500), browser.new_page(None)).await;
    assert!(blocked.is_err(), "the limit is not applied");
    let element = page.find("#count").await.unwrap().unwrap();
    drop(page);
    let page = tokio::time::timeout(Duration::from_secs(5), browser.new_page(None))
        .await
        .unwrap()
        .unwrap();
    assert!(
        element.text().await.is_err(),
        "the dropped page is still open"
    );

    // Kill our own child only: pending calls fail, and the next page restarts it.
    let pid = browser.pid().await.unwrap();
    let pending = page.call::<()>("() => new Promise(() => {})", Value::Null);
    let kill = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        kill(pid);
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(pending, kill)
    })
    .await
    .unwrap();
    assert!(result.unwrap_err().to_string().contains("closed"));
    page.close().await;
    let page = open(&browser, &base).await;
    assert_eq!(page.title().await.unwrap(), "Main page");
    assert_ne!(browser.pid().await, Some(pid));

    let pid = browser.pid().await.unwrap();
    drop(browser);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!is_running(pid), "Obscura outlived the browser");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unused_browser_is_stopped() {
    let Some(browser) = build_browser(1, Duration::from_secs(1), 0) else {
        return;
    };
    let base = serve().await;
    let page = open(&browser, &base).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(browser.status().await.running, "stopped under an open page");
    page.close().await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!browser.status().await.running, "still running");
    open(&browser, &base).await;
    assert!(browser.status().await.running);
    browser.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn status_counts_the_processes() {
    let Some(browser) = browser(1) else { return };
    browser.start().await.unwrap();
    let pid = browser.pid().await.unwrap();
    let status = browser.status().await;
    let own = status.processes.iter().find(|p| p.pid == pid).unwrap();
    assert_eq!(own.origin, Origin::Server);
    assert!(own.memory_mb > 0 && !own.worker);
    assert!(status.process_count >= 1 && status.total_memory_mb >= own.memory_mb);
    browser.close().await;
    let after = browser.status().await;
    assert!(after.processes.iter().all(|p| p.pid != pid), "still listed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_above_twice_the_memory_limit_is_recycled() {
    // Far below what Obscura needs, so that it is critical even under an open page.
    let Some(browser) = build_browser(1, Duration::ZERO, 1) else {
        return;
    };
    let base = serve().await;
    let page = open(&browser, &base).await;
    let pid = browser.pid().await.unwrap();
    tokio::time::sleep(Duration::from_millis(6500)).await;
    assert!(!browser.status().await.running, "still running");
    assert!(!is_running(pid));
    drop(page);
    open(&browser, &base).await;
    assert_ne!(browser.pid().await, Some(pid));
    browser.close().await;
}

#[tokio::test]
async fn missing_executable_is_explained() {
    let browser = Browser::new(BrowserConfig {
        obscura_path: "no/such/obscura.exe".into(),
        proxy: None,
        max_pages: 1,
        idle_timeout: Duration::ZERO,
        max_memory_mb: 0,
        failure_dir: std::env::temp_dir(),
        allow_private_network: false,
    });
    let error = browser.new_page(None).await.err().unwrap();
    assert!(error.to_string().contains("OBSCURA_PATH"), "{error:#}");
}

/// The test binary stands for an Obscura that refuses its command line.
#[tokio::test]
async fn a_browser_that_fails_to_start_says_why() {
    let browser = Browser::new(BrowserConfig {
        obscura_path: std::env::current_exe().unwrap(),
        proxy: None,
        max_pages: 1,
        idle_timeout: Duration::ZERO,
        max_memory_mb: 0,
        failure_dir: std::env::temp_dir(),
        allow_private_network: false,
    });
    let error = format!("{:#}", browser.new_page(None).await.err().unwrap());
    assert!(error.contains("stopped while starting"), "{error}");
    assert!(error.contains("stealth"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn web_animations_update_computed_style() {
    let Some(browser) = browser(1) else { return };
    let base = serve().await;
    let page = open(&browser, &base).await;
    let result: Value = page
        .call(
            r#"() => {
                const d = document.createElement('div');
                document.body.appendChild(d);
                const anim = d.animate(
                    [
                        { color: 'rgb(0, 0, 0)', transform: 'rotate(0deg)' },
                        { color: 'rgb(200, 100, 0)', transform: 'rotate(90deg)' },
                    ],
                    { duration: 4000, fill: 'both', easing: 'linear' }
                );
                anim.pause();
                anim.currentTime = 2000;
                const mid = {
                    color: getComputedStyle(d).color,
                    transform: getComputedStyle(d).transform,
                };
                anim.cancel();
                const after = {
                    color: getComputedStyle(d).color,
                    transform: getComputedStyle(d).transform,
                };
                return { mid, after };
            }"#,
            Value::Null,
        )
        .await
        .unwrap();
    assert_eq!(result["mid"]["color"], "rgb(100, 50, 0)");
    assert_eq!(
        result["mid"]["transform"],
        "matrix(0.707107, 0.707107, -0.707107, 0.707107, 0, 0)"
    );
    assert_eq!(result["after"]["transform"], "none");
    browser.close().await;
}

fn kill(pid: u32) {
    let status = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output()
    } else {
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .output()
    };
    assert!(status.unwrap().status.success());
}

fn is_running(pid: u32) -> bool {
    let output = if cfg!(windows) {
        std::process::Command::new("tasklist")
            .args(["/NH", "/FI", &format!("PID eq {pid}")])
            .output()
    } else {
        std::process::Command::new("ps")
            .args(["-p", &pid.to_string()])
            .output()
    };
    String::from_utf8_lossy(&output.unwrap().stdout).contains(&pid.to_string())
}
