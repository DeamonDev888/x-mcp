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
const BOOKMARK: &str = r#"[data-testid="bookmark"], [data-engagement-action="bookmark"] button[aria-pressed="false"], button[aria-label="Bookmark"], button[aria-label="Signet"], button[aria-label="Ajouter aux signets"]"#;
const BOOKMARKED: &str = r#"[data-testid="removeBookmark"], [data-engagement-action="bookmark"] button[aria-pressed="true"], button[aria-label="Remove Bookmark"], button[aria-label="Retirer des signets"], button[aria-label="Supprimer le signet"]"#;

/// Where we stand with an account, as told by its follow button.
#[derive(Debug, Clone, Copy)]
enum Relation {
    NotFollowed,
    Followed,
    /// A pending request to a protected account.
    Requested,
}

impl Relation {
    /// End of the button's `data-testid`, in the older interface.
    fn suffix(self) -> &'static str {
        match self {
            Self::NotFollowed => "-follow",
            Self::Followed => "-unfollow",
            Self::Requested => "-cancel",
        }
    }

    /// The button's accessible name in the newer interface, in English and French.
    fn names(self, user: &str) -> Vec<String> {
        let patterns: &[&str] = match self {
            Self::NotFollowed => &[
                "Follow @",
                "Follow back @",
                "Suivre @",
                "Suivre en retour @",
            ],
            Self::Followed => &[
                "Unfollow @",
                "Following @",
                "Se désabonner de @",
                "Se désabonner @",
                "Ne plus suivre @",
                "Abonné à @",
            ],
            Self::Requested => &[
                "Cancel follow request for @",
                "Annuler la demande d'abonnement à @",
                "Annuler la demande d’abonnement à @",
                "Annuler la demande de suivi de @",
            ],
        };
        patterns.iter().map(|p| format!("{p}{user}")).collect()
    }
}

const ANY: &[Relation] = &[
    Relation::NotFollowed,
    Relation::Followed,
    Relation::Requested,
];
const FOLLOWED: &[Relation] = &[Relation::Followed, Relation::Requested];
const NOT_FOLLOWED: &[Relation] = &[Relation::NotFollowed];

/// The Like or Repost button of a tweet: which state is wanted, and how to say it.
struct Switch {
    wanted: &'static str,
    other: &'static str,
    missing: &'static str,
    action: &'static str,
    /// Menu entries that confirm the click; none when the button acts at once.
    confirm: Vec<Sel>,
    /// URL fragments of X's API endpoints for this action, to capture refusals.
    endpoints: &'static [&'static str],
}

impl XScraper {
    pub async fn like(&self, tweet_id: &str) -> Result<()> {
        self.switch(
            tweet_id,
            Switch {
                wanted: LIKED,
                other: LIKE,
                missing: "bouton J'aime introuvable",
                action: "J'aime",
                confirm: Vec::new(),
                endpoints: &["favorite", "like"],
            },
        )
        .await
    }

    pub async fn unlike(&self, tweet_id: &str) -> Result<()> {
        self.switch(
            tweet_id,
            Switch {
                wanted: LIKE,
                other: LIKED,
                missing: "bouton Retirer J'aime introuvable",
                action: "retrait du J'aime",
                confirm: Vec::new(),
                endpoints: &["favorite", "unlike"],
            },
        )
        .await
    }

    pub async fn retweet(&self, tweet_id: &str) -> Result<()> {
        let mut confirm = vec![Sel::css(r#"[data-testid="retweetConfirm"]"#)];
        confirm.extend(menu_items(&["Repost", "Reposter"]));
        self.switch(
            tweet_id,
            Switch {
                wanted: REPOSTED,
                other: REPOST,
                missing: "bouton Reposter introuvable",
                action: "repost",
                confirm,
                endpoints: &["retweet", "repost"],
            },
        )
        .await
    }

    pub async fn unretweet(&self, tweet_id: &str) -> Result<()> {
        let mut confirm = vec![Sel::css(r#"[data-testid="unretweetConfirm"]"#)];
        confirm.extend(menu_items(&["Undo repost", "Annuler le repost"]));
        self.switch(
            tweet_id,
            Switch {
                wanted: REPOST,
                other: REPOSTED,
                missing: "bouton Annuler le repost introuvable",
                action: "annulation du repost",
                confirm,
                endpoints: &["retweet", "repost"],
            },
        )
        .await
    }

    pub async fn bookmark(&self, tweet_id: &str) -> Result<()> {
        self.switch(
            tweet_id,
            Switch {
                wanted: BOOKMARKED,
                other: BOOKMARK,
                missing: "bouton Signet introuvable",
                action: "ajout aux signets",
                confirm: Vec::new(),
                endpoints: &["CreateBookmark", "Bookmark", "bookmark"],
            },
        )
        .await
    }

    pub async fn unbookmark(&self, tweet_id: &str) -> Result<()> {
        self.switch(
            tweet_id,
            Switch {
                wanted: BOOKMARK,
                other: BOOKMARKED,
                missing: "bouton Retirer des signets introuvable",
                action: "retrait des signets",
                confirm: Vec::new(),
                endpoints: &["DeleteBookmark", "Bookmark", "bookmark"],
            },
        )
        .await
    }

    async fn switch(&self, tweet_id: &str, switch: Switch) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        if first_in(&article, switch.wanted).await?.is_some() {
            return self.unchanged();
        }
        let button = first_in(&article, switch.other)
            .await?
            .context(switch.missing)?;
        let action = switch.action;
        let mut outcome = Ok(());
        let responses = self
            .page
            .capture_responses(switch.endpoints, async {
                if switch.confirm.is_empty() {
                    self.submit(&button, action).await?;
                } else {
                    self.check_session().await?;
                    button.click().await?;
                    self.pause(500, 1000).await;
                    let what = format!("confirmation ({action})");
                    let confirm = self.expect_first(&what, secs(5), &switch.confirm).await?;
                    self.submit(&confirm, action).await?;
                }
                outcome = self
                    .settled(action, || self.tweet_shows(id, switch.wanted))
                    .await;
                Ok(())
            })
            .await?;
        if let Err(error) = outcome {
            if let Some(why) = api_refusal(&responses) {
                return Err(anyhow!("{error:#} ; réponse de X : {why}"));
            }
            return Err(error);
        }
        Ok(())
    }

    pub async fn follow(&self, username: &str) -> Result<()> {
        let user = valid_username(username)?;
        let what = format!("bouton Suivre de @{user}");
        let Some(button) = self
            .relation_button(user, &what, FOLLOWED, NOT_FOLLOWED)
            .await?
        else {
            return self.unchanged();
        };
        let action = format!("abonnement à @{user}");
        self.submit(&button, &action).await?;
        self.settled(&action, || self.follow_button(user, FOLLOWED))
            .await
    }

    pub async fn unfollow(&self, username: &str) -> Result<()> {
        let user = valid_username(username)?;
        let what = format!("bouton Se désabonner de @{user}");
        let Some(button) = self
            .relation_button(user, &what, NOT_FOLLOWED, FOLLOWED)
            .await?
        else {
            return self.unchanged();
        };
        self.check_session().await?;
        button.click().await?;
        self.pause(500, 1000).await;
        // The dialog's own button: the page under it may have one reading the same.
        // "Discard" withdraws a pending request.
        let labels = [
            "Unfollow",
            "Discard",
            "Se désabonner",
            "Ne plus suivre",
            "Abandonner",
            "Supprimer",
        ];
        let confirm = self
            .expect("confirmation de désabonnement", secs(5), || {
                self.confirm_button(&labels)
            })
            .await?;
        let action = format!("désabonnement de @{user}");
        self.submit(&confirm, &action).await?;
        self.settled(&action, || self.follow_button(user, NOT_FOLLOWED))
            .await
    }

    /// Opens the profile and returns the follow button to click; `None` if it already is in one
    /// of the `done` states.
    async fn relation_button(
        &self,
        user: &str,
        what: &str,
        done: &[Relation],
        from: &[Relation],
    ) -> Result<Option<Element>> {
        self.require_session().await?;
        self.goto(&format!("/{user}")).await?;
        self.expect(what, secs(20), || self.follow_button(user, ANY))
            .await?;
        if self.follow_button(user, done).await?.is_some() {
            return Ok(None);
        }
        self.pause(800, 1500).await;
        self.dismiss_overlays().await?;
        let button = self.follow_button(user, from).await?;
        button.context(what.to_owned()).map(Some)
    }

    /// Button of this very account: suggestions on the page have their own, naming other handles.
    async fn follow_button(&self, user: &str, relations: &[Relation]) -> Result<Option<Element>> {
        for suffix in relations.iter().map(|r| r.suffix()) {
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
        let names: Vec<String> = relations.iter().flat_map(|r| r.names(user)).collect();
        self.exact("button[aria-label]", &names).await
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
    pub(super) async fn tweet_shows(&self, tweet_id: &str, css: &str) -> Result<Option<Element>> {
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
