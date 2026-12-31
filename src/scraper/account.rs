//! Accounts: reading them from X's API responses, editing our profile, muting and blocking.
use super::*;

const MORE: &str = r#"[data-testid="userActions"]"#;
const NAME_FIELD: &str = r#"input[name="displayName"]"#;
const SAVE_PROFILE: &str = r#"[data-testid="Profile_Save_Button"]"#;

/// What can be changed on our own profile; `None` leaves a field as it is.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProfileUpdate<'a> {
    pub name: Option<&'a str>,
    pub bio: Option<&'a str>,
    pub location: Option<&'a str>,
    pub website: Option<&'a str>,
}

impl ProfileUpdate<'_> {
    fn check(&self) -> Result<()> {
        if self.name.is_none()
            && self.bio.is_none()
            && self.location.is_none()
            && self.website.is_none()
        {
            bail!("aucun champ du profil à modifier");
        }
        if self.name.is_some_and(|n| n.trim().is_empty()) {
            bail!("le nom du profil ne peut pas être vide");
        }
        for (what, value, max) in [
            ("le nom", self.name, 50),
            ("la bio", self.bio, 160),
            ("la localisation", self.location, 30),
            ("le site web", self.website, 100),
        ] {
            if value.is_some_and(|v| v.chars().count() > max) {
                bail!("{what} est limité à {max} caractères");
            }
        }
        Ok(())
    }
}

/// One of the two silencing actions of a profile's menu, or its undoing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moderation {
    Mute,
    Unmute,
    Block,
    Unblock,
}

impl Moderation {
    /// The control that does it. Unblocking is a button of the profile itself, the others are
    /// entries of its menu.
    fn control(self) -> &'static str {
        match self {
            Self::Mute => r#"[data-testid="mute"]"#,
            Self::Unmute => r#"[data-testid="unmute"]"#,
            Self::Block => r#"[data-testid="block"]"#,
            Self::Unblock => r#"[data-testid$="-unblock"]"#,
        }
    }

    /// Whether the account's card shows the action as done.
    fn is_done_on(self, user: &XUser) -> bool {
        match self {
            Self::Mute => user.muted == Some(true),
            Self::Unmute => user.muted == Some(false),
            Self::Block => user.blocked == Some(true),
            Self::Unblock => user.blocked == Some(false),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mute => "mise en sourdine",
            Self::Unmute => "fin de la sourdine",
            Self::Block => "blocage",
            Self::Unblock => "déblocage",
        }
    }

    fn asks_confirmation(self) -> bool {
        matches!(self, Self::Block | Self::Unblock)
    }
}

/// The first of the two places X puts a value, depending on the age of the endpoint.
fn either<'a>(user: &'a Value, new: &str, old: &str) -> Option<&'a Value> {
    user.pointer(new)
        .or_else(|| user.pointer(old))
        .filter(|v| !v.is_null())
}

fn as_user(user: &Value, base: &str) -> Option<XUser> {
    let text = |new, old| either(user, new, old).and_then(Value::as_str);
    let number = |new, old| either(user, new, old).and_then(Value::as_u64);
    let flag = |new, old| either(user, new, old).and_then(Value::as_bool);
    let username = text("/core/screen_name", "/legacy/screen_name")?;
    Some(XUser {
        username: username.to_owned(),
        url: format!("{base}/{username}"),
        name: text("/core/name", "/legacy/name").unwrap_or("").to_owned(),
        bio: text("/profile_bio/description", "/legacy/description")
            .unwrap_or("")
            .to_owned(),
        location: text("/location/location", "/legacy/location")
            .unwrap_or("")
            .to_owned(),
        website: text(
            "/profile_bio/entities/url/urls/0/expanded_url",
            "/legacy/entities/url/urls/0/expanded_url",
        )
        .map(str::to_owned),
        followers: number("/relationship_counts/followers", "/legacy/followers_count"),
        following: number("/relationship_counts/following", "/legacy/friends_count"),
        posts: number("/tweet_counts/tweets", "/legacy/statuses_count"),
        followed_by_me: flag("/relationship_perspectives/following", "/legacy/following"),
        follows_me: flag(
            "/relationship_perspectives/followed_by",
            "/legacy/followed_by",
        ),
        muted: flag("/relationship_perspectives/muting", "/legacy/muting"),
        blocked: flag("/relationship_perspectives/blocking", "/legacy/blocking"),
    })
}

/// Accounts listed by a timeline payload: each sits under `user_results`.
fn extract_users(json: &Value, base: &str, out: &mut Vec<XUser>) {
    match json {
        Value::Array(items) => items.iter().for_each(|v| extract_users(v, base, out)),
        Value::Object(map) => {
            for (key, value) in map {
                if key == "user_results" {
                    if let Some(user) = value.get("result").and_then(|u| as_user(u, base))
                        && !out.iter().any(|u| u.username == user.username)
                    {
                        out.push(user);
                    }
                } else {
                    extract_users(value, base, out);
                }
            }
        }
        _ => {}
    }
}

impl XScraper {
    /// Opens `path` and returns what X's API answered to it under the operation `operation`.
    async fn api_payloads(
        &self,
        path: &str,
        operation: &str,
        scrolls: usize,
    ) -> Result<Vec<Value>> {
        let marker = format!("/{operation}");
        let responses = self
            .page
            .capture_responses(&[&marker], async {
                self.goto(path).await?;
                self.pause(5000, 6000).await;
                for _ in 0..scrolls {
                    self.human_scroll().await?;
                    self.pause(1500, 2500).await;
                }
                Ok(())
            })
            .await?;
        self.check_session().await?;
        if let Some(notice) = self
            .state()
            .await?
            .notice
            .filter(|n| n.kind != NoticeKind::Empty)
        {
            return Err(notice.error());
        }
        let payloads: Vec<Value> = responses
            .iter()
            .filter_map(|r| serde_json::from_str(&r.body).ok())
            .collect();
        if payloads.is_empty() {
            bail!(
                "X n'a renvoyé aucune donnée ({operation}) : il la refuse parfois à ce navigateur"
            );
        }
        Ok(payloads)
    }

    async fn users_at(&self, path: &str, operation: &str, limit: usize) -> Result<Vec<XUser>> {
        let payloads = self
            .api_payloads(path, operation, (limit / 20).min(5))
            .await?;
        let mut users = Vec::new();
        payloads
            .iter()
            .for_each(|p| extract_users(p, &self.base, &mut users));
        users.truncate(limit);
        Ok(users)
    }

    /// The account asked for, or our own.
    async fn account_name(&self, username: Option<&str>) -> Result<String> {
        Ok(match username {
            Some(name) => valid_username(name)?.to_owned(),
            None => self.signed_in_handle().await?,
        })
    }

    pub async fn account_info(&self, username: Option<&str>) -> Result<XUser> {
        self.require_session().await?;
        let user = self.account_name(username).await?;
        let payloads = self
            .api_payloads(&format!("/{user}"), "UserByScreenName", 0)
            .await?;
        payloads
            .iter()
            .filter_map(|p| p.pointer("/data/user/result"))
            .find_map(|u| as_user(u, &self.base))
            .with_context(|| format!("compte @{user} introuvable"))
    }

    pub async fn following(&self, username: Option<&str>, limit: usize) -> Result<Vec<XUser>> {
        self.require_session().await?;
        let user = self.account_name(username).await?;
        self.users_at(&format!("/{user}/following"), "Following", limit)
            .await
    }

    pub async fn followers(&self, username: Option<&str>, limit: usize) -> Result<Vec<XUser>> {
        self.require_session().await?;
        let user = self.account_name(username).await?;
        self.users_at(&format!("/{user}/followers"), "Followers", limit)
            .await
    }

    pub async fn list_members(&self, list_id: &str, limit: usize) -> Result<Vec<XUser>> {
        let id = valid_id(list_id)?;
        self.require_session().await?;
        self.users_at(&format!("/i/lists/{id}/members"), "ListMembers", limit)
            .await
    }

    pub async fn update_profile(&self, update: ProfileUpdate<'_>) -> Result<()> {
        update.check()?;
        self.require_session().await?;
        self.goto("/settings/profile").await?;
        let name = [Sel::css(NAME_FIELD)];
        let name = self
            .expect_first("formulaire du profil", secs(30), &name)
            .await?;
        // Saving before the current values arrive would blank the fields left untouched.
        let filled = || async {
            let value: String = name.call("el => el.value", Value::Null).await?;
            Ok((!value.is_empty()).then_some(()))
        };
        self.expect("valeurs actuelles du profil", secs(20), filled)
            .await?;
        self.pause(1500, 2500).await;
        for (css, value) in [
            (NAME_FIELD, update.name),
            (r#"textarea[name="description"]"#, update.bio),
            (r#"input[name="location"]"#, update.location),
            (r#"input[name="url"]"#, update.website),
        ] {
            let Some(value) = value else { continue };
            let field = self.page.find(css).await?;
            let field = field.context("champ du profil introuvable, rien n'a été enregistré")?;
            field.fill(value).await?;
            self.pause(300, 600).await;
            if field.call::<String>("el => el.value", Value::Null).await? != value {
                bail!("le champ du profil n'a pas pris la valeur, rien n'a été enregistré");
            }
        }
        let save = self.page.find(SAVE_PROFILE).await?;
        let save = save.context("bouton Enregistrer introuvable, rien n'a été enregistré")?;
        let action = "modification du profil";
        self.before_submit().await?;
        let responses = self
            .page
            .capture_responses(&["update_profile"], async {
                // A plain click: X's overlay catches a click aimed at the button's position.
                save.call::<()>("el => { el.click(); }", Value::Null)
                    .await
                    .with_context(|| format!("{action} : état inconnu, vérifiez sur X"))
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("X refuse la modification du profil à ce navigateur, rien n'a changé : {why}");
        }
        let closed = || async { Ok(self.page.find(SAVE_PROFILE).await?.is_none().then_some(())) };
        match self.poll(secs(15), closed).await {
            Ok(Some(())) => Ok(()),
            _ => Err(self.unconfirmed(action).await),
        }
    }

    /// Shows the control of `action` on the profile already on screen. Changes nothing on X.
    async fn moderation_control(&self, user: &str, action: Moderation) -> Result<()> {
        let what = format!("{} : commande du profil @{user}", action.label());
        let control = [Sel::css(action.control())];
        // The menu does not always open on the first try.
        let mut attempts = 1;
        loop {
            let shown = async {
                self.pause(1500, 2500).await;
                self.dismiss_overlays().await?;
                if action != Moderation::Unblock {
                    self.expect_first(&what, secs(20), &[Sel::css(MORE)])
                        .await?;
                    self.click_redrawn(&what, &[Sel::css(MORE)]).await?;
                }
                self.expect_first(&what, secs(5), &control).await.map(drop)
            };
            match shown.await {
                Err(e) if attempts < 3 && !e.is::<AuthError>() => attempts += 1,
                done => return done,
            }
            self.goto(&format!("/{user}")).await?;
        }
    }

    /// Mutes, blocks or undoes it. Only the account's card, read again, says whether it worked:
    /// the menu and X's HTTP answers have reported a failure for actions that X had applied.
    pub async fn moderate(&self, username: &str, action: Moderation) -> Result<()> {
        let user = valid_username(username)?;
        if action.is_done_on(&self.account_info(Some(user)).await?) {
            return Ok(());
        }
        let what = format!("{} de @{user}", action.label());
        self.moderation_control(user, action).await?;
        let control = [Sel::css(action.control())];
        self.before_submit().await?;
        let mut clicked = Ok(());
        let responses = self
            .page
            .capture_responses(&["/mutes/", "/blocks/"], async {
                clicked = async {
                    self.click_redrawn(&what, &control).await?;
                    if action.asks_confirmation() {
                        self.pause(500, 1000).await;
                        let confirm = [Sel::css(r#"[data-testid="confirmationSheetConfirm"]"#)];
                        self.click_redrawn(&what, &confirm).await?;
                    }
                    anyhow::Ok(())
                }
                .await;
                Ok(())
            })
            .await;
        // Errors are not passed on from here: the click may have reached X.
        let mut card_read = false;
        for _ in 0..2 {
            self.pause(2000, 3000).await;
            if let Ok(card) = self.account_info(Some(user)).await {
                if action.is_done_on(&card) {
                    return Ok(());
                }
                card_read = true;
            }
        }
        // "Nothing changed" may only be claimed once the card has shown it.
        let refusal = responses.ok().and_then(|r| api_refusal(&r));
        if let Some(why) = &refusal
            && card_read
        {
            bail!("X refuse {what} à ce navigateur, rien n'a changé : {why}");
        }
        let mut error = self.unconfirmed(&what).await;
        if let Some(why) = refusal {
            error = anyhow!("{error} ; réponse de X : {why}");
        }
        Err(match clicked {
            Ok(()) => error,
            Err(click) => anyhow!("{error} ; clic : {click:#}"),
        })
    }
}
