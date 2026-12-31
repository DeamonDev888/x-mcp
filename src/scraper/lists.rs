//! X lists.
use super::*;

const CHECKBOX: &str = r#"[role="checkbox"]"#;

/// Walks an X API payload and collects the objects that are lists, once each.
fn extract_lists(json: &Value, base: &str, out: &mut Vec<XList>) {
    match json {
        Value::Array(items) => items.iter().for_each(|v| extract_lists(v, base, out)),
        Value::Object(map) => match as_list(map, base) {
            Some(list) if out.iter().any(|l| l.id == list.id) => {}
            Some(list) => out.push(list),
            None => map.values().for_each(|v| extract_lists(v, base, out)),
        },
        _ => {}
    }
}

fn as_list(map: &serde_json::Map<String, Value>, base: &str) -> Option<XList> {
    let name = map.get("name")?.as_str().filter(|n| !n.is_empty())?;
    let mode = map.get("mode")?.as_str()?;
    if !["public", "private"]
        .iter()
        .any(|m| mode.eq_ignore_ascii_case(m))
    {
        return None;
    }
    // `id` may be an opaque GraphQL key; only the numeric form is usable in a URL.
    let id = ["id_str", "id"]
        .iter()
        .filter_map(|k| map.get(*k))
        .find_map(|v| match v {
            Value::String(s) => valid_id(s).ok().map(str::to_owned),
            Value::Number(n) => n.as_u64().map(|n| n.to_string()),
            _ => None,
        })?;
    Some(XList {
        url: format!("{base}/i/lists/{id}"),
        name: name.to_owned(),
        member_count: map.get("member_count").and_then(Value::as_u64),
        mode: mode.to_owned(),
        id,
    })
}

/// Id of the list whose page, or a page under it, is at `url`.
fn list_id_in(url: &str) -> Option<&str> {
    let id = url
        .split_once("/i/lists/")?
        .1
        .split(['/', '?', '#'])
        .next()?;
    valid_id(id).ok()
}

async fn is_ticked(checkbox: &Element) -> Result<bool> {
    checkbox
        .call(
            "(el) => el.checked === true || el.getAttribute('aria-checked') === 'true'",
            Value::Null,
        )
        .await
}

const PICKER_ATTEMPTS: usize = 4;

impl XScraper {
    /// Reads the lists from X's own API responses: the page's markup does not expose their ids.
    pub async fn user_lists(&self) -> Result<Vec<XList>> {
        self.require_session().await?;
        // Les listes sont celles du compte connecté, jamais d'un autre : chaque compte a les siennes.
        let handle = self.signed_in_handle().await?;
        let responses = self
            .page
            .capture_responses(&["graphql", "Lists"], async {
                self.goto(&format!("/{handle}/lists")).await?;
                self.pause(5000, 6000).await;
                self.human_scroll().await?;
                self.pause(4000, 5000).await;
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
            bail!("aucune réponse de l'API de X captée sur la page des listes de @{handle}");
        }
        let mut lists = Vec::new();
        payloads
            .iter()
            .for_each(|p| extract_lists(p, &self.base, &mut lists));
        Ok(lists)
    }

    pub(super) async fn signed_in_handle(&self) -> Result<String> {
        let handle = self
            .poll(secs(10), || async { Ok(self.state().await?.handle) })
            .await?
            .context("compte connecté non reconnu sur la page de X")?;
        Ok(valid_username(&handle)?.to_owned())
    }

    /// Creates a list and returns its id.
    pub async fn create_list(
        &self,
        name: &str,
        description: &str,
        private: bool,
    ) -> Result<String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 25 {
            bail!("le nom d'une liste doit faire de 1 à 25 caractères");
        }
        if description.chars().count() > 100 {
            bail!("la description d'une liste est limitée à 100 caractères");
        }
        self.require_session().await?;
        self.open_list_form().await?;

        let field = [Sel::css(r#"input[name="name"]"#)];
        let field = self
            .expect_first("champ du nom de la liste", secs(45), &field)
            .await?;
        self.refuse_cookies().await?;
        field.fill(name).await?;
        // A page still starting up may reset what was just written.
        self.pause(2000, 3000).await;
        if field.call::<String>("el => el.value", Value::Null).await? != name {
            field.fill(name).await?;
        }
        if !description.is_empty() {
            let field = self.page.find(r#"textarea[name="description"]"#).await?;
            field
                .context("champ de description introuvable")?
                .fill(description)
                .await?;
        }
        if private {
            let toggle = self
                .page
                .find(r#"input[type="checkbox"]"#)
                .await?
                .context("case « privée » introuvable")?;
            if !is_ticked(&toggle).await? {
                toggle.click().await?;
                self.pause(300, 600).await;
                if !is_ticked(&toggle).await? {
                    bail!("impossible de rendre la liste privée, elle n'a pas été créée");
                }
            }
        }
        self.pause(500, 1000).await;

        let next = self
            .next_button()
            .await?
            .context("bouton Suivant introuvable ou désactivé, liste non créée")?;
        let action = format!("création de la liste « {name} »");
        self.submit(&next, &action).await?;
        let id = self
            .poll(secs(15), || async {
                Ok(list_id_in(&self.page.url().await?).map(str::to_owned))
            })
            .await;
        match id {
            Ok(Some(id)) => Ok(id),
            _ => Err(self.unconfirmed(&action).await),
        }
    }

    /// Opened directly: X reads `/i/lists` as the lists of a user named "i", which stays empty.
    /// When X sends that address back home, the form is reached from the account's lists page.
    async fn open_list_form(&self) -> Result<()> {
        self.goto("/i/lists/create").await?;
        self.pause(2000, 3000).await;
        self.dismiss_overlays().await?;
        self.check_session().await?;
        if self
            .page
            .url()
            .await?
            .trim_end_matches('/')
            .ends_with("/home")
        {
            let handle = self.signed_in_handle().await?;
            self.goto(&format!("/{handle}/lists")).await?;
            self.pause(2000, 3000).await;
            self.dismiss_overlays().await?;
            let link = [Sel::css(r#"a[href="/i/lists/create"]"#)];
            self.expect_first("bouton de nouvelle liste", secs(20), &link)
                .await?
                .click()
                .await?;
        }
        Ok(())
    }

    async fn next_button(&self) -> Result<Option<Element>> {
        for css in [
            r#"[data-testid="NextButton"]"#,
            r#"[aria-label="Next"]"#,
            r#"[aria-label="Suivant"]"#,
        ] {
            if let Some(button) = self.page.find(css).await?
                && usable(&button).await?
            {
                return Ok(Some(button));
            }
        }
        self.labelled_button(&self.body().await?, &["Next", "Suivant"])
            .await
    }

    pub async fn delete_list(&self, list_id: &str) -> Result<()> {
        let id = valid_id(list_id)?;
        self.require_session().await?;
        let delete = ["Delete List", "Supprimer la liste"].map(|text| Sel::text(BUTTON, text));
        self.goto(&format!("/i/lists/{id}/info")).await?;
        self.pause(2000, 3000).await;
        let button = match self.poll(secs(8), || self.page.find_first(&delete)).await? {
            Some(button) => button,
            None => {
                self.check_session().await?;
                self.goto(&format!("/i/lists/{id}")).await?;
                let edit = [
                    r#"a[href$="/info"]"#,
                    r#"[aria-label="Edit List"]"#,
                    r#"[aria-label="Modifier la liste"]"#,
                ];
                let what = "bouton Modifier la liste (êtes-vous propriétaire ?)";
                self.expect_first(what, secs(10), &edit.map(Sel::css))
                    .await?
                    .click()
                    .await?;
                self.expect_first("bouton Supprimer la liste", secs(10), &delete)
                    .await?
            }
        };
        self.require_list_page(id).await?;
        self.refuse_cookies().await?;
        button.click().await?;
        self.pause(1000, 2000).await;
        let confirm = [Sel::css(r#"[data-testid="confirmationSheetConfirm"]"#)];
        let confirm = self
            .expect_first("confirmation de suppression", secs(5), &confirm)
            .await?;
        self.require_list_page(id).await?;
        let action = format!("suppression de la liste {id}");
        self.submit(&confirm, &action).await?;
        // X leaves the page of a list it has deleted, but losing the session also leaves it.
        let left = self
            .poll(secs(10), || async {
                let state = self.state().await?;
                Ok((state.signed_in && list_id_in(&state.url) != Some(id)).then_some(()))
            })
            .await;
        match left {
            Ok(Some(())) => Ok(()),
            _ => Err(self.unconfirmed(&action).await),
        }
    }

    async fn require_list_page(&self, id: &str) -> Result<()> {
        let url = self.page.url().await?;
        if list_id_in(&url) != Some(id) {
            bail!(
                "la page affichée ({url}) n'est pas celle de la liste {id}, rien n'a été supprimé"
            );
        }
        Ok(())
    }

    pub async fn add_user_to_list(&self, username: &str, list: &str) -> Result<()> {
        let user = valid_username(username)?;
        self.require_session().await?;
        let name = self.list_name(list).await?;
        self.set_membership(user, &name, true).await
    }

    pub async fn remove_user_from_list(&self, username: &str, list: &str) -> Result<()> {
        let user = valid_username(username)?;
        self.require_session().await?;
        let name = self.list_name(list).await?;
        self.set_membership(user, &name, false).await
    }

    /// Changes what is given of one of our lists, through its edit dialog.
    pub async fn update_list(
        &self,
        list_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        private: Option<bool>,
    ) -> Result<()> {
        let id = valid_id(list_id)?;
        let name = name.map(str::trim);
        if name.is_none() && description.is_none() && private.is_none() {
            bail!("aucun champ de la liste à modifier");
        }
        if name.is_some_and(|n| n.is_empty() || n.chars().count() > 25) {
            bail!("le nom d'une liste doit faire de 1 à 25 caractères");
        }
        if description.is_some_and(|d| d.chars().count() > 100) {
            bail!("la description d'une liste est limitée à 100 caractères");
        }
        self.require_session().await?;
        self.goto(&format!("/i/lists/{id}")).await?;
        let edit = [Sel::css(format!(r#"a[href="/i/lists/{id}/info"]"#))];
        self.expect_first("bouton Modifier la liste (la vôtre ?)", secs(30), &edit)
            .await?
            .click()
            .await?;
        let field = [Sel::css(r#"input[name="name"]"#)];
        let field = self
            .expect_first("formulaire de la liste", secs(30), &field)
            .await?;
        // Let the current values arrive before changing any.
        self.pause(2000, 3000).await;
        for (css, value) in [
            (r#"input[name="name"]"#, name),
            (r#"textarea[name="description"]"#, description),
        ] {
            let Some(value) = value else { continue };
            let target = self.page.find(css).await?;
            let target = target.context("champ de la liste introuvable, rien n'a été modifié")?;
            target.fill(value).await?;
            self.pause(300, 600).await;
            if target.call::<String>("el => el.value", Value::Null).await? != value {
                bail!("le champ n'a pas pris la valeur, rien n'a été modifié");
            }
        }
        drop(field);
        if let Some(private) = private {
            let toggle = self
                .page
                .find(r#"input[type="checkbox"]"#)
                .await?
                .context("case « privée » introuvable, rien n'a été modifié")?;
            if is_ticked(&toggle).await? != private {
                toggle.click().await?;
                self.pause(300, 600).await;
                if is_ticked(&toggle).await? != private {
                    bail!("impossible de changer la confidentialité, rien n'a été modifié");
                }
            }
        }
        let done = self
            .labelled_button(&self.body().await?, &["Done", "Terminé", "OK"])
            .await?
            .context("bouton de validation introuvable, rien n'a été modifié")?;
        let action = format!("modification de la liste {id}");
        let responses = self
            .page
            .capture_responses(&["/UpdateList"], self.submit(&done, &action))
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusée par X : {why}");
        }
        if !responses.is_empty() {
            return Ok(());
        }
        let closed = || async {
            let open = self.page.find(r#"input[name="name"]"#).await?.is_some();
            Ok((!open).then_some(()))
        };
        match self.poll(secs(15), closed).await {
            Ok(Some(())) => Ok(()),
            _ => Err(self.unconfirmed(&action).await),
        }
    }

    /// Adds users one by one. One failure does not stop the batch; X limiting requests or
    /// closing the session does, and the remaining users are reported as failed.
    pub async fn bulk_add_users(&self, usernames: &[String], list: &str) -> Result<BatchResult> {
        self.require_session().await?;
        let name = self.list_name(list).await?;
        let mut result = BatchResult::default();
        for (i, username) in usernames.iter().enumerate() {
            if i > 0 {
                self.pause(2000, 4000).await;
            }
            let added = async {
                self.set_membership(valid_username(username)?, &name, true)
                    .await
            };
            let Err(error) = added.await else {
                result.added.push(username.clone());
                continue;
            };
            let auth = error.is::<AuthError>();
            if auth && i == 0 {
                return Err(error);
            }
            if auth || error.is::<RateLimited>() {
                tracing::error!("ajouts à « {name} » interrompus à {username} : {error:#}");
                result.failed.extend_from_slice(&usernames[i..]);
                break;
            }
            tracing::warn!("{username} non ajouté à « {name} » : {error:#}");
            result.failed.push(username.clone());
        }
        Ok(result)
    }

    /// The dialog on a profile shows names only, so an id has to be translated.
    async fn list_name(&self, list: &str) -> Result<String> {
        let list = list.trim();
        if list.is_empty() {
            bail!("liste non précisée");
        }
        if valid_id(list).is_err() {
            return Ok(list.to_owned());
        }
        let lists = self.user_lists().await?;
        let found = lists
            .iter()
            .find(|l| l.id == list)
            .or_else(|| lists.iter().find(|l| l.name.trim() == list));
        found
            .map(|l| l.name.clone())
            .with_context(|| format!("liste {list} absente de vos listes"))
    }

    /// Opens, from a profile, the dialog that ticks the lists the account belongs to.
    async fn open_list_picker(&self, user: &str) -> Result<()> {
        self.goto(&format!("/{user}")).await?;
        let more = [Sel::css(r#"[data-testid="userActions"]"#)];
        let what = format!("menu du profil @{user}");
        let loaded = self.expect_first(&what, secs(10), &more).await;
        if let Err(e) = loaded {
            if e.is::<AuthError>() || self.state().await.is_ok_and(|s| s.notice.is_some()) {
                return Err(e);
            }
            self.page.reload().await?;
            self.expect_first(&what, secs(10), &more).await?;
        }
        self.pause(2000, 4000).await;
        self.human_scroll().await?;
        self.dismiss_overlays().await?;
        self.expect_first(&what, secs(5), &more)
            .await?
            .click()
            .await?;

        let item = r#"[role="menuitem"]"#;
        let entry = [
            Sel::css(r#"[data-testid="addRemoveFromLists"]"#),
            Sel::text(item, "Add/remove from Lists"),
            Sel::text(item, "Ajouter/retirer des listes"),
            Sel::text(item, "Lists"),
            Sel::text(item, "Listes"),
            Sel::css(r#"a[href*="add_member"]"#),
        ];
        self.click_redrawn("option Ajouter/retirer des listes", &entry)
            .await?;
        self.expect_first("choix des listes", secs(10), &[Sel::css(CHECKBOX)])
            .await?;
        Ok(())
    }

    async fn set_membership(&self, user: &str, list: &str, member: bool) -> Result<()> {
        // X often opens the picker without any list; nothing is submitted yet, so start over.
        let mut attempts = 1;
        while let Err(e) = self.open_list_picker(user).await {
            if attempts == PICKER_ATTEMPTS
                || e.is::<AuthError>()
                || self.state().await.is_ok_and(|s| s.notice.is_some())
            {
                return Err(e);
            }
            attempts += 1;
        }
        self.pause(500, 1000).await;

        let Some(checkbox) = self.list_checkbox(list).await? else {
            bail!("liste « {list} » absente du choix proposé par X");
        };
        if is_ticked(&checkbox).await? == member {
            return Ok(());
        }
        // Without a Save button, ticking the box is what submits the change.
        let action = if member {
            format!("ajout de @{user} à « {list} »")
        } else {
            format!("retrait de @{user} de « {list} »")
        };
        let mut shown = false;
        let responses = self
            .page
            .capture_responses(&["/ListAddMember", "/ListRemoveMember"], async {
                self.submit(&checkbox, &action).await?;
                shown = self
                    .finish_membership(&checkbox, member)
                    .await
                    .unwrap_or(false);
                Ok(())
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusé par X : {why}");
        }
        // X's answer to the change is the proof; the dialog alone when none was seen.
        if !responses.is_empty() || shown {
            return Ok(());
        }
        Err(self.unconfirmed(&action).await)
    }

    /// Clicks an element X may redraw at any moment: a click on a removed element does nothing,
    /// so it is found again. Not for a click that submits something.
    pub(super) async fn click_redrawn(&self, what: &str, selectors: &[Sel]) -> Result<()> {
        let mut attempts = 0;
        loop {
            let element = self.expect_first(what, secs(5), selectors).await?;
            match element.click().await {
                Err(e) if attempts < 4 && format!("{e:#}").contains("stale element") => {
                    attempts += 1;
                    self.pause(300, 600).await;
                }
                done => return done,
            }
        }
    }

    /// Saves the choice if X asks for it; true once the page confirms the change.
    async fn finish_membership(&self, checkbox: &Element, member: bool) -> Result<bool> {
        let ticked = || async { Ok((is_ticked(checkbox).await? == member).then_some(())) };
        if self.poll(secs(5), ticked).await?.is_none() {
            return Ok(false);
        }
        self.pause(500, 1000).await;
        let save = match self.page.find(r#"[data-testid="fileListSave"]"#).await? {
            Some(button) => Some(button),
            None => {
                self.labelled_button(&self.body().await?, &["Save", "Enregistrer"])
                    .await?
            }
        };
        if let Some(save) = save {
            save.click().await?;
            let closed = || async { Ok(self.page.find(CHECKBOX).await?.is_none().then_some(())) };
            if self.poll(secs(8), closed).await?.is_none() {
                return Ok(false);
            }
            self.pause(500, 1000).await;
        } else {
            // X unticks the box if it refuses the change.
            self.pause(1500, 2000).await;
            if is_ticked(checkbox).await? != member {
                return Ok(false);
            }
        }
        let refused = self.toast().await?.is_some_and(|t| is_rate_limit(&t.text));
        Ok(!refused && !self.state().await?.signed_out)
    }

    /// Finds the list by its exact name, scrolling the dialog since long ones load as they go.
    async fn list_checkbox(&self, name: &str) -> Result<Option<Element>> {
        let mut previous = None;
        for _ in 0..20 {
            let mut boxes = self.page.find_all(CHECKBOX).await?;
            let mut found = Vec::new();
            for (i, checkbox) in boxes.iter().enumerate() {
                if checkbox.call(js::HAS_EXACT_TEXT, json!(name)).await? {
                    found.push(i);
                }
            }
            match found[..] {
                [i] => return Ok(Some(boxes.swap_remove(i))),
                [] => {}
                _ => bail!("plusieurs listes s'appellent « {name} »"),
            }
            let Some(last) = boxes.last() else { break };
            let text = last.text().await?;
            if previous.as_ref() == Some(&text) {
                break;
            }
            previous = Some(text);
            last.call::<Value>("(el) => { el.scrollIntoView(); return null; }", Value::Null)
                .await?;
            self.pause(500, 1000).await;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_extractor() {
        let payload = json!({"data": {"entries": [
            {"list": {"id_str": "11", "id": "TGlzdDox", "name": "A", "mode": "Private", "member_count": 3,
                      "owner": {"id_str": "99", "name": "nested", "mode": "public"}}},
            {"list": {"id": 22, "name": "B", "mode": "public"}},
            {"list": {"id_str": "11", "name": "A", "mode": "Private"}},
            {"user": {"id_str": "33", "name": "not a list", "member_count": 1}},
            {"other": {"id_str": "44", "name": "odd", "mode": "Dark"}},
            {"opaque": {"id": "TGlzdDox", "name": "no number", "mode": "public"}},
        ]}});
        let mut lists = Vec::new();
        extract_lists(&payload, "https://x.com", &mut lists);
        let ids: Vec<_> = lists.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["11", "22"]);
        assert_eq!(lists[0].member_count, Some(3));
        assert_eq!(lists[1].url, "https://x.com/i/lists/22");
    }

    #[test]
    fn list_urls() {
        assert_eq!(list_id_in("https://x.com/i/lists/12/info?a=1"), Some("12"));
        assert_eq!(list_id_in("https://x.com/i/lists/123?x"), Some("123"));
        assert_eq!(list_id_in("https://x.com/a/lists"), None);
        assert_eq!(list_id_in("https://x.com/i/lists/create"), None);
    }
}
