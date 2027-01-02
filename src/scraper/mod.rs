//! Everything that knows about X's pages. One `XScraper` drives one tab.
//!
//! An `AuthError` leaves this module only when nothing has been submitted to X, so that the
//! caller may repeat the operation after recovering the session. Hence two kinds of waits:
//! `expect` reports session problems as `AuthError` and belongs before a submission;
//! after one, only `poll` and `unconfirmed` may be used.
mod account;
mod dms;
mod interactions;
mod js;
mod lists;
mod posts;
mod profile_image;
pub(crate) use posts::split_content;
mod read;
mod web;
pub use account::{Moderation, ProfileUpdate};

use crate::auth::{AuthError, AuthState};
use crate::browser::{Element, Page, ResponseBody, Sel, WaitUntil};
use crate::types::*;
use anyhow::{Context, Result, anyhow, bail};
use rand::Rng;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const BUTTON: &str = r#"button, [role="button"]"#;
const MENU_ITEM: &str = r#"[role="menuitem"]"#;
/// Any button of a tweet's action bar, in either interface.
const ACTIONS: &str = r#"[data-testid="reply"], [data-testid="like"], [data-testid="unlike"], [data-engagement-action] button"#;
const POLL: Duration = Duration::from_millis(250);

pub struct XScraper {
    pub(crate) page: Page,
    pub(crate) failure_dir: PathBuf,
    base: String,
    /// Multiplier for the settling pauses and the typing delay.
    pace: f64,
    toast_timeout: Duration,
    /// Set when an action found X already as asked.
    unchanged: AtomicBool,
}

/// Result of reading a timeline.
pub struct Timeline {
    pub tweets: Vec<TweetItem>,
    pub title: String,
}

/// Result of reading `/notifications` (both tweets and non-tweet notifications).
pub struct NotificationsFeed {
    pub tweets: Vec<TweetItem>,
    pub notifications: Vec<NotificationItem>,
    pub title: String,
}

/// Result of reading a tweet and its surrounding conversation (ancestors + replies).
pub struct TweetThread {
    pub ancestors: Vec<TweetItem>,
    pub tweet: Option<TweetItem>,
    pub replies: Vec<TweetItem>,
    pub title: String,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum NoticeKind {
    Challenge,
    Login,
    Locked,
    /// Our own account, as opposed to `Suspended`: the profile being looked at.
    OwnSuspended,
    Rate,
    Missing,
    Suspended,
    Protected,
    Error,
    Empty,
}

/// A message X shows instead of the content that was asked for.
#[derive(Debug, Deserialize)]
struct Notice {
    kind: NoticeKind,
    text: String,
}

#[derive(Debug, Deserialize)]
struct PageState {
    url: String,
    title: String,
    notice: Option<Notice>,
    tweets: usize,
    #[serde(default)]
    notifications: usize,
    signed_in: bool,
    /// Login links or form, and no sign of a session. A public page can look like this.
    signed_out: bool,
    handle: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Toast {
    text: String,
    post: Option<String>,
}

/// X refused after a submission because of too many requests; a batch must stop there.
#[derive(Debug)]
struct RateLimited(String);

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for RateLimited {}

impl NoticeKind {
    fn auth_state(self) -> Option<AuthState> {
        Some(match self {
            Self::Login => AuthState::Expired,
            Self::Locked => AuthState::Locked,
            Self::OwnSuspended => AuthState::Suspended,
            Self::Rate => AuthState::RateLimited,
            _ => return None,
        })
    }
}

impl Notice {
    fn error(&self) -> anyhow::Error {
        if let Some(state) = self.kind.auth_state() {
            return AuthError::new(state).into();
        }
        let what = match self.kind {
            NoticeKind::Challenge => "X demande une vérification anti-robot ; réessayez plus tard",
            NoticeKind::Missing => "introuvable sur X",
            NoticeKind::Suspended => "compte suspendu",
            NoticeKind::Protected => "compte protégé",
            NoticeKind::Empty => "la page est vide",
            _ if is_load_error(&self.text) => "X n'a pas pu charger la page",
            _ => "X signale une erreur",
        };
        anyhow!("{what} (« {} »)", self.text)
    }

    /// Consecutive polls after which the notice is trusted. A load error can be transient.
    fn patience(&self) -> u32 {
        if self.kind == NoticeKind::Error {
            12
        } else {
            2
        }
    }
}

/// Whether X's error message is about a page or a part of it that did not load, as opposed to
/// an action it did not carry out ("Something went wrong. Try reposting again in a minute.").
fn is_load_error(text: &str) -> bool {
    let text = text.to_lowercase();
    ["reload", "recharg", "actualis", "another shot"]
        .iter()
        .any(|s| text.contains(s))
}

fn is_rate_limit(text: &str) -> bool {
    let text = text.to_lowercase();
    ["too many requests", "rate limit", "trop de requêtes"]
        .iter()
        .any(|s| text.contains(s))
}

fn valid_username(raw: &str) -> Result<&str> {
    const PAGES: [&str; 9] = [
        "home",
        "explore",
        "search",
        "settings",
        "notifications",
        "messages",
        "compose",
        "login",
        "i",
    ];
    let name = raw.trim().trim_start_matches('@');
    let ok = (1..=15).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !ok || PAGES.iter().any(|p| name.eq_ignore_ascii_case(p)) {
        bail!("nom d'utilisateur X invalide : {raw:?}");
    }
    Ok(name)
}

fn valid_id(raw: &str) -> Result<&str> {
    let id = raw.trim();
    if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
        bail!("identifiant X invalide (chiffres attendus) : {raw:?}");
    }
    Ok(id)
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

impl XScraper {
    pub fn new(page: Page, failure_dir: PathBuf) -> Self {
        Self {
            page,
            failure_dir,
            base: "https://x.com".into(),
            pace: 1.0,
            toast_timeout: secs(30),
            unchanged: AtomicBool::new(false),
        }
    }

    /// Points the scraper at a local fixture server, with shorter waits.
    #[doc(hidden)]
    pub fn for_tests(self, base_url: &str, pace: f64, toast_timeout: Duration) -> Self {
        Self {
            base: base_url.trim_end_matches('/').into(),
            pace,
            toast_timeout,
            ..self
        }
    }

    /// Whether an action of this scraper had nothing to do: X already was as asked (tweet not
    /// reposted, account already followed…), and nothing was submitted.
    pub fn was_unchanged(&self) -> bool {
        self.unchanged.load(Ordering::Relaxed)
    }

    /// Success of an action that had nothing to do.
    fn unchanged(&self) -> Result<()> {
        self.unchanged.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub async fn close(self) {
        self.page.close().await
    }

    /// Loads /home and says what X makes of our session, with the account's handle if shown.
    /// A page that cannot be recognised or loaded is an error, never `Expired`.
    pub async fn auth_state(&self) -> Result<(AuthState, Option<String>)> {
        self.goto("/home").await?;
        let deadline = Instant::now() + secs(20);
        let mut seen = 0;
        let mut previous = None;
        loop {
            let state = self.state().await;
            let expired = Instant::now() >= deadline;
            match state {
                Ok(PageState {
                    notice: Some(notice),
                    ..
                }) => {
                    seen = if previous == Some(notice.kind) {
                        seen + 1
                    } else {
                        1
                    };
                    previous = Some(notice.kind);
                    if seen >= notice.patience() {
                        match notice.kind.auth_state() {
                            Some(state) => return Ok((state, None)),
                            // An empty home timeline says nothing about the session.
                            None if notice.kind != NoticeKind::Empty || expired => {
                                return Err(notice.error());
                            }
                            None => {}
                        }
                    }
                }
                Ok(state) if state.signed_in && state.url.starts_with(&self.base) => {
                    return Ok((AuthState::Active, state.handle));
                }
                Ok(state) if expired => {
                    bail!(
                        "état de la session X indéterminé : page non reconnue (« {} », {})",
                        state.title,
                        state.url
                    )
                }
                Err(e) if expired => return Err(e.context("état de la session X indéterminé")),
                _ => (seen, previous) = (0, None),
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Fails with `AuthError` unless the session is active. Skips /home when the page already
    /// on screen shows a session.
    async fn require_session(&self) -> Result<()> {
        if let Ok(state) = self.state().await
            && state.signed_in
            && state.notice.is_none()
            && state.url.starts_with(&self.base)
        {
            return Ok(());
        }
        match self.auth_state().await? {
            (AuthState::Active, _) => Ok(()),
            (state, _) => Err(AuthError::new(state).into()),
        }
    }

    async fn goto(&self, path: &str) -> Result<()> {
        let url = format!("{}{path}", self.base);
        tracing::debug!(%url, "navigation");
        self.page
            .goto(&url, WaitUntil::DomContentLoaded, secs(60))
            .await
    }

    async fn state(&self) -> Result<PageState> {
        self.page.call(js::STATE, Value::Null).await
    }

    async fn toast(&self) -> Result<Option<Toast>> {
        self.page.call(js::TOAST, Value::Null).await
    }

    /// Random pause so that X's asynchronous UI settles.
    async fn pause(&self, min_ms: u64, max_ms: u64) {
        let ms = rand::rng().random_range(min_ms..=max_ms) as f64 * self.pace;
        tokio::time::sleep(Duration::from_millis(ms as u64)).await;
    }

    /// Waits until the page holds `css` or a message of X, `cap` at most, then pauses briefly.
    /// Never fails: what follows decides what a page without either means.
    async fn settle(&self, css: &str, cap: Duration, min_ms: u64, max_ms: u64) {
        let ready = || async {
            if self.page.find(css).await?.is_some() {
                return Ok(Some(()));
            }
            Ok(self.state().await?.notice.map(drop))
        };
        // A page that cannot be probed is reported by what follows.
        let _ = self.poll(cap.mul_f64(self.pace), ready).await;
        self.pause(min_ms, max_ms).await;
    }

    async fn human_scroll(&self) -> Result<()> {
        self.page.scroll_by(500).await?;
        self.pause(500, 1500).await;
        self.page.scroll_by(-300).await?;
        self.pause(500, 1000).await;
        Ok(())
    }

    /// Polls `probe` until it yields a value; `None` on timeout. Errors are retried, because
    /// evaluation fails while the page navigates, and returned only if the last attempt failed.
    async fn poll<T, F, Fut>(&self, timeout: Duration, mut probe: F) -> Result<Option<T>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Option<T>>>,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let result = probe().await;
            if matches!(result, Ok(Some(_))) || Instant::now() >= deadline {
                return result;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Like `poll`, but fails with X's own explanation when the page shows one.
    /// Only before a submission: it may return an `AuthError`.
    async fn expect<T, F, Fut>(&self, what: &str, timeout: Duration, mut probe: F) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Option<T>>>,
    {
        let deadline = Instant::now() + timeout;
        let mut seen = 0;
        loop {
            let result = probe().await;
            if let Ok(Some(found)) = result {
                return Ok(found);
            }
            let notice = self
                .state()
                .await
                .ok()
                .and_then(|s| s.notice)
                .filter(|n| n.kind != NoticeKind::Empty);
            seen = if notice.is_some() { seen + 1 } else { 0 };
            let expired = Instant::now() >= deadline;
            if let Some(notice) = notice.filter(|n| expired || seen >= n.patience()) {
                return Err(notice.error());
            }
            if expired {
                result?;
                self.check_session().await?;
                let what = format!("{what} (après {} s)", timeout.as_secs());
                return Err(self.not_found(&what).await);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn expect_first(&self, what: &str, timeout: Duration, sels: &[Sel]) -> Result<Element> {
        self.expect(what, timeout, || self.page.find_first(sels))
            .await
    }

    /// Fails if the page on screen shows that the session is gone or restricted.
    async fn check_session(&self) -> Result<()> {
        let state = self.state().await?;
        if state.signed_out {
            return Err(AuthError::new(AuthState::Expired).into());
        }
        match state.notice {
            Some(notice) if notice.kind.auth_state().is_some() => Err(notice.error()),
            _ => Ok(()),
        }
    }

    /// Last check before a click that X acts upon. Also sets old toasts aside.
    async fn before_submit(&self) -> Result<()> {
        self.check_session().await?;
        self.page
            .call::<Value>(js::FORGET_TOASTS, Value::Null)
            .await
            .map(drop)
    }

    /// Clicks, once, a button that changes something on X.
    async fn submit(&self, button: &Element, action: &str) -> Result<()> {
        self.before_submit().await?;
        button.click().await.map_err(|e| {
            anyhow!("{action} : état inconnu, vérifiez sur X avant de réessayer ; clic : {e:#}")
        })
    }

    /// Error for a submission the page did not confirm, with what X shows. Never an `AuthError`.
    async fn unconfirmed(&self, action: &str) -> anyhow::Error {
        let toast = self.toast().await.ok().flatten().map(|t| t.text);
        let notice = match toast {
            Some(_) => None,
            None => self.state().await.ok().and_then(|s| s.notice),
        };
        let notice = notice.filter(|n| n.kind != NoticeKind::Empty);
        let mut limited = notice.as_ref().is_some_and(|n| n.kind == NoticeKind::Rate);
        // X's words as they are: what they are about is the action, not the loading of the page.
        let shown = toast.or_else(|| {
            notice.map(|n| match n.kind.auth_state() {
                Some(_) => n.error().to_string(),
                None => n.text,
            })
        });
        let mut message =
            format!("{action} : non confirmé, état inconnu, vérifiez sur X avant de réessayer");
        if let Some(text) = shown {
            limited = limited || is_rate_limit(&text);
            message.push_str(&format!(" ; la page indique « {text} »"));
        }
        if limited {
            RateLimited(message).into()
        } else {
            anyhow!(message)
        }
    }

    /// Fails on a page that shows the session gone, or a message instead of its content.
    async fn check_page(&self) -> Result<()> {
        self.check_session().await?;
        match self.state().await?.notice {
            Some(notice) if notice.kind != NoticeKind::Empty => Err(notice.error()),
            _ => Ok(()),
        }
    }

    /// First visible, enabled button whose whole text is one of `labels`.
    async fn labelled_button(&self, scope: &Element, labels: &[&str]) -> Result<Option<Element>> {
        for label in labels {
            for button in scope.find_all(Sel::text(BUTTON, *label)).await? {
                if button.text().await?.trim().to_lowercase() == label.to_lowercase()
                    && usable(&button).await?
                {
                    return Ok(Some(button));
                }
            }
        }
        Ok(None)
    }

    async fn body(&self) -> Result<Element> {
        self.page.find("body").await?.context("page sans <body>")
    }

    /// Refuses optional cookies if the banner is up. Never accepts them.
    async fn refuse_cookies(&self) -> Result<()> {
        const REFUSE: [&str; 4] = [
            "Refuse non-essential cookies",
            "Refuser les cookies non essentiels",
            "Reject all",
            "Tout refuser",
        ];
        for text in REFUSE {
            if let Some(button) = self.page.find(Sel::text(BUTTON, text)).await?
                && button.is_visible().await?
            {
                tracing::info!(text, "cookies facultatifs refusés");
                button.click().await?;
                self.pause(800, 1200).await;
                break;
            }
        }
        Ok(())
    }

    /// Clears menus, promotional dialogs and the cookie banner. Must not run while a composer
    /// or a form is open: Escape and "Fermer" would close it.
    async fn dismiss_overlays(&self) -> Result<()> {
        self.page.press("Escape").await?;
        self.pause(300, 500).await;
        self.refuse_cookies().await?;
        let promos = [
            Sel::css(r#"[role="dialog"] [aria-label="Fermer"]"#),
            Sel::css(r#"[data-testid="xMigrationBottomBar"] [role="button"]"#),
            Sel::text(BUTTON, "Not now"),
            Sel::text(BUTTON, "Pas maintenant"),
            Sel::text(BUTTON, "Maybe later"),
            Sel::text(BUTTON, "Peut-être plus tard"),
        ];
        for sel in promos {
            if let Some(button) = self.page.find(sel).await?
                && button.is_visible().await?
            {
                button.click().await?;
                self.pause(400, 600).await;
            }
        }
        Ok(())
    }

    /// Opens a tweet's page and returns its own article, not its parent's or a reply's.
    async fn open_tweet(&self, tweet_id: &str) -> Result<Element> {
        self.goto(&format!("/i/web/status/{tweet_id}")).await?;
        self.tweet_article(tweet_id).await?;
        // The buttons may be drawn after the text; a missing one is reported by the action.
        let _ = self
            .poll(secs(5), || self.tweet_shows(tweet_id, ACTIONS))
            .await;
        self.pause(800, 1500).await;
        self.human_scroll().await?;
        self.dismiss_overlays().await?;
        self.tweet_article(tweet_id).await
    }

    async fn tweet_article(&self, tweet_id: &str) -> Result<Element> {
        self.expect(&format!("tweet {tweet_id}"), secs(20), || {
            self.find_tweet(tweet_id)
        })
        .await
    }

    async fn find_tweet(&self, tweet_id: &str) -> Result<Option<Element>> {
        for article in self.page.find_all("article").await? {
            if article.call(js::IS_TWEET, json!(tweet_id)).await? {
                return Ok(Some(article));
            }
        }
        Ok(None)
    }
}

/// X's own words when its API refused a change.
fn api_refusal(responses: &[ResponseBody]) -> Option<String> {
    responses
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(&r.body).ok())
        .find_map(|body| {
            let message = body.pointer("/errors/0/message")?.as_str()?;
            Some(message.to_owned())
        })
}

/// Whether X's API carried out a change: an answer with data. Call `api_refusal` first.
fn api_accepted(responses: &[ResponseBody]) -> bool {
    responses
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(&r.body).ok())
        .any(|body| body.get("data").is_some_and(|data| !data.is_null()))
}

fn menu_items(names: &[&str]) -> Vec<Sel> {
    names.iter().map(|n| Sel::text(MENU_ITEM, *n)).collect()
}

async fn value_of(field: &Element) -> Result<String> {
    field.call("el => el.value", Value::Null).await
}

async fn first_in(scope: &Element, css: &str) -> Result<Option<Element>> {
    Ok(scope.find_all(css).await?.into_iter().next())
}

async fn usable(el: &Element) -> Result<bool> {
    Ok(el.is_visible().await? && el.is_enabled().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usernames() {
        assert_eq!(valid_username("@NASA").unwrap(), "NASA");
        assert_eq!(valid_username(" a_1 ").unwrap(), "a_1");
        for bad in [
            "",
            "@",
            "a/b",
            "a b",
            "é",
            "sixteen_chars_xx",
            "x?y=1",
            "Home",
            "i",
        ] {
            assert!(valid_username(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn ids() {
        assert_eq!(valid_id(" 123 ").unwrap(), "123");
        for bad in ["", "12a", "1/2", "-1", "١٢", "123456789012345678901"] {
            assert!(valid_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn x_error_messages() {
        let message = |text: &str| {
            Notice {
                kind: NoticeKind::Error,
                text: text.into(),
            }
            .error()
            .to_string()
        };
        assert!(message("Something went wrong. Try reloading.").contains("charger la page"));
        let refused = message("Something went wrong. Try reposting again in a minute.");
        assert!(!refused.contains("charger") && refused.contains("Try reposting"));
    }

    #[test]
    fn rate_limit_messages() {
        assert!(is_rate_limit("Too Many Requests, slow down"));
        assert!(!is_rate_limit("Your post was sent"));
    }

    /// The tool layer spawns these futures.
    #[allow(dead_code)]
    fn futures_are_send(x: &XScraper) {
        fn send<T: Send>(_: T) {}
        send(x.auth_state());
        send(x.profile("a", 1));
        send(x.send_tweet("a", None));
        send(x.quote("1", "a"));
        send(x.like("1"));
        send(x.retweet("1"));
        send(x.follow("a"));
        send(x.create_list("a", "", true));
        send(x.delete_list("1"));
        send(x.bulk_add_users(&[], "a"));
    }
}
