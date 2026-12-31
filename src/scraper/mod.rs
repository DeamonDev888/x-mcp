//! Everything that knows about X's pages. One `XScraper` drives one tab.
//!
//! An `AuthError` leaves this module only when nothing has been submitted to X, so that the
//! caller may repeat the operation after recovering the session. Hence two kinds of waits:
//! `expect` reports session problems as `AuthError` and belongs before a submission;
//! after one, only `poll` and `unconfirmed` may be used.
mod account;
mod interactions;
mod js;
mod lists;
mod posts;
pub(crate) use posts::split_content;
mod read;
pub use account::{Moderation, ProfileUpdate};

use crate::auth::{AuthError, AuthState};
use crate::browser::{Element, Page, ResponseBody, Sel, WaitUntil};
use crate::types::*;
use anyhow::{Context, Result, anyhow, bail};
use rand::Rng;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const BUTTON: &str = r#"button, [role="button"]"#;
const POLL: Duration = Duration::from_millis(250);

pub struct XScraper {
    pub(crate) page: Page,
    pub(crate) failure_dir: PathBuf,
    base: String,
    /// Multiplier for the settling pauses and the typing delay.
    pace: f64,
    toast_timeout: Duration,
}

/// Result of reading a timeline.
pub struct Timeline {
    pub tweets: Vec<TweetItem>,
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
            _ => "X n'a pas pu charger la page",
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
                bail!(
                    "{what} : introuvable sur la page après {} s",
                    timeout.as_secs()
                );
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
        let notice = async {
            self.state()
                .await
                .ok()?
                .notice
                .map(|n| n.error().to_string())
        };
        let shown = match toast {
            Some(text) => Some(text),
            None => notice.await,
        };
        let message = match &shown {
            Some(text) => {
                format!(
                    "{action} : non confirmé, état inconnu, vérifiez sur X avant de réessayer ; la page indique « {text} »"
                )
            }
            None => {
                format!("{action} : non confirmé, état inconnu, vérifiez sur X avant de réessayer")
            }
        };
        let limited = shown.is_some_and(|t| {
            is_rate_limit(&t) || t == AuthError::new(AuthState::RateLimited).message
        });
        if limited {
            RateLimited(message).into()
        } else {
            anyhow!(message)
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
        self.pause(2000, 4000).await;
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
