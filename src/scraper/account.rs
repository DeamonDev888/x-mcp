//! Accounts: reading them from X's API responses, editing our profile, muting and blocking.
use super::{profile_image::Slot, *};

const NAME_FIELD: &str = r#"input[name="displayName"], [role="dialog"] input[name="name"]"#;
const SAVE_PROFILE: &str = r#"[data-testid="Profile_Save_Button"]"#;

/// What a page shows once the data of an operation has arrived, or carries if it came with it.
fn ready_mark(operation: &str) -> String {
    let shown = match operation {
        "UserByScreenName" => r#"[data-testid="UserName"]"#,
        _ => r#"[data-testid="UserCell"]"#,
    };
    format!(
        r#"{shown}, [data-testid="emptyState"], {}, {}"#,
        web::DATA,
        web::ACCOUNT_SHOWN
    )
}

/// What can be changed on our own profile; `None` leaves a field as it is.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProfileUpdate<'a> {
    pub name: Option<&'a str>,
    pub bio: Option<&'a str>,
    pub location: Option<&'a str>,
    pub website: Option<&'a str>,
    /// Image files: their centre is cropped to X's shapes.
    pub avatar: Option<&'a Path>,
    pub banner: Option<&'a Path>,
}

impl ProfileUpdate<'_> {
    fn check(&self) -> Result<()> {
        if self.name.is_none()
            && self.bio.is_none()
            && self.location.is_none()
            && self.website.is_none()
            && self.avatar.is_none()
            && self.banner.is_none()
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
    /// The control that does it, in the older interface. Unblocking is a button of the profile
    /// itself, the others are entries of its menu.
    fn test_id(self) -> &'static str {
        match self {
            Self::Mute => r#"[data-testid="mute"]"#,
            Self::Unmute => r#"[data-testid="unmute"]"#,
            Self::Block => r#"[data-testid="block"]"#,
            Self::Unblock => r#"[data-testid$="-unblock"]"#,
        }
    }

    /// Its names in the newer interface, in English and French.
    fn names(self, user: &str) -> Vec<String> {
        let verbs: &[&str] = match self {
            Self::Mute => &["Mute", "Masquer"],
            Self::Unmute => &["Unmute", "Ne plus masquer", "Réafficher"],
            Self::Block => &["Block", "Bloquer"],
            Self::Unblock => &["Unblock", "Débloquer"],
        };
        verbs.iter().map(|verb| format!("{verb} @{user}")).collect()
    }

    /// The button of the dialog that confirms it, if X asks.
    fn confirmation(self) -> &'static [&'static str] {
        match self {
            Self::Mute => &[],
            Self::Unmute => &["Unmute", "Ne plus masquer", "Réafficher"],
            Self::Block => &["Block", "Bloquer"],
            Self::Unblock => &["Unblock", "Débloquer"],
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
}

/// Adds what `from` knows to `into`.
fn merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => from
            .iter()
            .for_each(|(k, v)| merge(into.entry(k.as_str()).or_insert(Value::Null), v)),
        (into, from) if !from.is_null() => into.clone_from(from),
        _ => {}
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
    /// Opens `path` and returns what X's API answered to it under the operation `operation`,
    /// whether the page asked for it or came with it.
    async fn api_payloads(
        &self,
        path: &str,
        operation: &str,
        scrolls: usize,
    ) -> Result<Vec<Value>> {
        let url = format!("{}{path}", self.base);
        let marker = format!("/{operation}");
        let responses = self
            .page
            .capture_responses(&[&url, &marker], async {
                self.goto(path).await?;
                self.settle(&ready_mark(operation), secs(8), 250, 500).await;
                // Each scroll asks X for more: they stay spaced.
                for _ in 0..scrolls {
                    self.human_scroll().await?;
                    self.pause(600, 1200).await;
                }
                Ok(())
            })
            .await?;
        self.check_page().await?;
        let payloads = web::payloads(&responses, &url, operation);
        if payloads.is_empty() {
            let ui = self.interface().await;
            bail!(
                "X n'a fourni aucune donnée ({operation}, interface {}) : il les refuse parfois à ce navigateur, ou leur format a changé",
                ui.as_deref().unwrap_or("non reconnue")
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
        // The newer interface answers in several parts, each with some of the fields.
        let mut card = Value::Null;
        payloads
            .iter()
            .filter_map(|p| {
                p.pointer("/data/user/result")
                    .or_else(|| p.pointer("/data/user_result_by_screen_name/result"))
            })
            .filter(|u| {
                either(u, "/core/screen_name", "/legacy/screen_name")
                    .and_then(Value::as_str)
                    .is_none_or(|name| name.eq_ignore_ascii_case(&user))
            })
            .for_each(|u| merge(&mut card, u));
        as_user(&card, &self.base).with_context(|| format!("compte @{user} introuvable"))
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
        // Before opening X: an unreadable image changes nothing.
        let mut images = Vec::new();
        for (path, slot) in [(update.banner, Slot::Banner), (update.avatar, Slot::Avatar)] {
            if let Some(path) = path {
                images.push(profile_image::prepare(path, slot).await?);
            }
        }
        self.require_session().await?;
        self.goto("/settings/profile").await?;
        let name = [Sel::css(NAME_FIELD)];
        let name = self
            .expect_first("formulaire du profil", secs(30), &name)
            .await?;
        // Saving before the current values arrive would blank the fields left untouched.
        let filled = || async { Ok((!value_of(&name).await?.is_empty()).then_some(())) };
        self.expect("valeurs actuelles du profil", secs(20), filled)
            .await?;
        self.pause(800, 1500).await;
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
            if value_of(&field).await? != value {
                bail!("le champ du profil n'a pas pris la valeur, rien n'a été enregistré");
            }
        }
        for image in &images {
            self.choose_image(image).await?;
        }
        let classic = self.page.find(SAVE_PROFILE).await?;
        let is_classic = classic.is_some();
        let save = match classic {
            Some(button) => Some(button),
            None => {
                let labels = ["Save".to_owned(), "Enregistrer".to_owned()];
                self.exact(r#"[role="dialog"] button, main button"#, &labels)
                    .await?
            }
        };
        let save = save.context("bouton Enregistrer introuvable, rien n'a été enregistré")?;
        let action = "modification du profil";
        self.before_submit().await?;
        let responses = self
            .page
            .capture_responses(&["update_profile", "UpdateProfile", "upload.json"], async {
                // A plain click: X's overlay catches a click aimed at the button's position.
                save.call::<()>("el => { el.click(); }", Value::Null)
                    .await
                    .with_context(|| format!("{action} : état inconnu, vérifiez sur X"))
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("X refuse la modification du profil à ce navigateur, rien n'a changé : {why}");
        }
        let open = if is_classic { SAVE_PROFILE } else { NAME_FIELD };
        // The login page has no form either.
        let closed = || async {
            let gone = self.page.find(open).await?.is_none();
            Ok((gone && !self.state().await?.signed_out).then_some(()))
        };
        // The images are sent when saving.
        let wait = if images.is_empty() { 15 } else { 60 };
        match self.poll(secs(wait), closed).await {
            Ok(Some(())) => Ok(()),
            _ => Err(self.unconfirmed(action).await),
        }
    }

    /// The control of `action` on the profile on screen, its menu open if it is in there.
    async fn moderation_entry(&self, user: &str, action: Moderation) -> Result<Option<Element>> {
        if let Some(found) = self.page.find(action.test_id()).await? {
            return Ok(Some(found));
        }
        let css = if action == Moderation::Unblock {
            "button[aria-label]"
        } else {
            MENU_ITEM
        };
        self.exact(css, &action.names(user)).await
    }

    /// Shows the control of `action` on the profile already on screen. Changes nothing on X.
    async fn moderation_control(&self, user: &str, action: Moderation) -> Result<()> {
        let what = format!("{} : commande du profil @{user}", action.label());
        // The menu does not always open on the first try.
        let mut attempts = 1;
        loop {
            let shown = async {
                self.pause(800, 1500).await;
                self.dismiss_overlays().await?;
                if action != Moderation::Unblock {
                    self.click_found(&what, secs(20), || self.profile_menu())
                        .await?;
                }
                self.expect(&what, secs(5), || self.moderation_entry(user, action))
                    .await
                    .map(drop)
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
            return self.unchanged();
        }
        let what = format!("{} de @{user}", action.label());
        self.moderation_control(user, action).await?;
        self.before_submit().await?;
        let mut clicked = Ok(());
        let responses = self
            .page
            .capture_responses(&["/mutes/", "/blocks/"], async {
                clicked = async {
                    self.click_found(&what, secs(5), || self.moderation_entry(user, action))
                        .await?;
                    let labels = action.confirmation();
                    if !labels.is_empty() {
                        self.pause(500, 1000).await;
                        let confirm = || self.confirm_button(labels);
                        // Undoing a mute may or may not ask.
                        if action != Moderation::Unmute
                            || self.poll(secs(3), confirm).await?.is_some()
                        {
                            self.click_found(&what, secs(5), confirm).await?;
                        }
                    }
                    anyhow::Ok(())
                }
                .await;
                Ok(())
            })
            .await;
        // Errors are not passed on from here: the click may have reached X.
        let mut card_read = false;
        // X may take a moment to apply it: the second reading waits longer.
        for (min, max) in [(1000, 2000), (2500, 3500)] {
            self.pause(min, max).await;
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
