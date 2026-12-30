//! Like, repost and follow. Each clicks once, then waits for the button to show the new state.
use super::*;

// The `data-engagement-action` forms are those of X's newer front end.
const LIKE: &str =
    r#"[data-testid="like"], [data-engagement-action="like"] button[aria-pressed="false"]"#;
const LIKED: &str =
    r#"[data-testid="unlike"], [data-engagement-action="like"] button[aria-pressed="true"]"#;
const REPOST: &str =
    r#"[data-testid="retweet"], [data-engagement-action="retweet"] button[aria-pressed="false"]"#;
const REPOSTED: &str =
    r#"[data-testid="unretweet"], [data-engagement-action="retweet"] button[aria-pressed="true"]"#;

/// "-cancel" is a pending request to a protected account.
const FOLLOWED: &[&str] = &["-unfollow", "-cancel"];

impl XScraper {
    pub async fn like(&self, tweet_id: &str) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        if first_in(&article, LIKED).await?.is_some() {
            return Ok(());
        }
        let button = first_in(&article, LIKE)
            .await?
            .context("bouton J'aime introuvable")?;
        self.submit(&button, "J'aime").await?;
        self.settled("J'aime", || self.tweet_shows(id, LIKED)).await
    }

    pub async fn unlike(&self, tweet_id: &str) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        if first_in(&article, LIKE).await?.is_some() {
            return Ok(());
        }
        let button = first_in(&article, LIKED)
            .await?
            .context("bouton Retirer J'aime introuvable")?;
        self.submit(&button, "retrait du J'aime").await?;
        self.settled("retrait du J'aime", || self.tweet_shows(id, LIKE))
            .await
    }

    pub async fn retweet(&self, tweet_id: &str) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        if first_in(&article, REPOSTED).await?.is_some() {
            return Ok(());
        }
        self.check_session().await?;
        first_in(&article, REPOST)
            .await?
            .context("bouton Reposter introuvable")?
            .click()
            .await?;
        self.pause(500, 1000).await;
        let confirm = [
            Sel::css(r#"[data-testid="retweetConfirm"]"#),
            Sel::text(r#"[role="menuitem"]"#, "Repost"),
        ];
        let confirm = self
            .expect_first("confirmation du repost", secs(5), &confirm)
            .await?;
        self.submit(&confirm, "repost").await?;
        self.settled("repost", || self.tweet_shows(id, REPOSTED))
            .await
    }

    pub async fn unretweet(&self, tweet_id: &str) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        if first_in(&article, REPOST).await?.is_some() {
            return Ok(());
        }
        self.check_session().await?;
        first_in(&article, REPOSTED)
            .await?
            .context("bouton Annuler le repost introuvable")?
            .click()
            .await?;
        self.pause(500, 1000).await;
        let confirm = [
            Sel::css(r#"[data-testid="unretweetConfirm"]"#),
            Sel::text(r#"[role="menuitem"]"#, "Undo repost"),
            Sel::text(r#"[role="menuitem"]"#, "Annuler le repost"),
        ];
        let confirm = self
            .expect_first("confirmation d'annulation du repost", secs(5), &confirm)
            .await?;
        self.submit(&confirm, "annulation du repost").await?;
        self.settled("annulation du repost", || self.tweet_shows(id, REPOST))
            .await
    }

    pub async fn follow(&self, username: &str) -> Result<()> {
        let user = valid_username(username)?;
        self.require_session().await?;
        self.goto(&format!("/{user}")).await?;
        let what = format!("bouton Suivre de @{user}");
        self.expect(&what, secs(20), || {
            self.follow_button(user, &["-follow", "-unfollow", "-cancel"])
        })
        .await?;
        if self.follow_button(user, FOLLOWED).await?.is_some() {
            return Ok(());
        }
        self.pause(2000, 4000).await;
        self.dismiss_overlays().await?;
        let button = self
            .follow_button(user, &["-follow"])
            .await?
            .context(what)?;
        let action = format!("abonnement à @{user}");
        self.submit(&button, &action).await?;
        self.settled(&action, || self.follow_button(user, FOLLOWED))
            .await
    }

    pub async fn unfollow(&self, username: &str) -> Result<()> {
        let user = valid_username(username)?;
        self.require_session().await?;
        self.goto(&format!("/{user}")).await?;
        let what = format!("bouton Se désabonner de @{user}");
        self.expect(&what, secs(20), || {
            self.follow_button(user, &["-follow", "-unfollow", "-cancel"])
        })
        .await?;
        if self.follow_button(user, &["-follow"]).await?.is_some() {
            return Ok(());
        }
        self.pause(1500, 2500).await;
        self.dismiss_overlays().await?;
        let button = self.follow_button(user, FOLLOWED).await?.context(what)?;
        self.check_session().await?;
        button.click().await?;
        self.pause(500, 1000).await;
        let confirm = [
            Sel::css(r#"[data-testid="confirmationSheetConfirm"]"#),
            Sel::text(BUTTON, "Unfollow"),
            Sel::text(BUTTON, "Se désabonner"),
        ];
        let confirm = self
            .expect_first("confirmation de désabonnement", secs(5), &confirm)
            .await?;
        let action = format!("désabonnement de @{user}");
        self.submit(&confirm, &action).await?;
        self.settled(&action, || self.follow_button(user, &["-follow"]))
            .await
    }

    /// Button of this very account: suggestions on the page have their own, naming other handles.
    async fn follow_button(&self, user: &str, suffixes: &[&str]) -> Result<Option<Element>> {
        for suffix in suffixes {
            for button in self
                .page
                .find_all(Sel::css(format!(r#"[data-testid$="{suffix}"]"#)))
                .await?
            {
                let label = button.attr("aria-label").await?.unwrap_or_default();
                let mut handles = label.split_whitespace().filter_map(|w| w.strip_prefix('@'));
                if handles.any(|h| h.eq_ignore_ascii_case(user)) {
                    return Ok(Some(button));
                }
            }
        }
        Ok(None)
    }

    /// Opens the Repost / Quote menu of a tweet, already reposted or not.
    pub(super) async fn open_repost_menu(&self, tweet_id: &str) -> Result<()> {
        let article = self.open_tweet(tweet_id).await?;
        self.check_session().await?;
        let button = first_in(&article, &format!("{REPOST}, {REPOSTED}")).await?;
        button
            .context("bouton Reposter introuvable")?
            .click()
            .await?;
        self.pause(500, 1000).await;
        Ok(())
    }

    /// Looks the tweet up again: the page may have re-rendered it.
    async fn tweet_shows(&self, tweet_id: &str, css: &str) -> Result<Option<Element>> {
        match self.find_tweet(tweet_id).await? {
            Some(article) => first_in(&article, css).await,
            None => Ok(None),
        }
    }

    /// The new state must appear and last: X shows it at once and reverts it if refused.
    async fn settled<F, Fut>(&self, action: &str, done: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Option<Element>>>,
    {
        if let Ok(Some(_)) = self.poll(secs(8), &done).await {
            self.pause(1500, 2000).await;
            if let Ok(Some(_)) = done().await {
                return Ok(());
            }
        }
        Err(self.unconfirmed(action).await)
    }
}
