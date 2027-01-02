//! X lists.
use super::*;

// The fields of the list form, then those of the newer interface, which have no name.
const NAME_FIELD: &str = r#"input[name="name"], [role="dialog"] input[maxlength="25"]"#;
const DESCRIPTION_FIELD: &str =
    r#"textarea[name="description"], [role="dialog"] textarea[maxlength="100"]"#;
/// Search input inside the list's "Manage members" -> "Suggested" dialog.
const MEMBER_SEARCH: &str = r#"[data-testid="SearchBox_Search_Input"], [role="dialog"] input[type="search"], [role="dialog"] input[type="text"], [role="dialog"] input[placeholder*="Search" i], [role="dialog"] input[placeholder*="Rechercher" i], [role="dialog"] input[aria-label*="Search" i], [role="dialog"] input[aria-label*="Rechercher" i]"#;

/// `(user)`: finds the Add or Remove button for `@user` in the currently open Manage members list.
/// Returns `{ state: "add" | "remove" }` and tags the button with `data-x-mcp-member-btn`.
const FIND_MEMBER_BUTTON: &str = r#"(user) => {
  document.querySelectorAll('[data-x-mcp-member-btn]').forEach((el) => el.removeAttribute('data-x-mcp-member-btn'));
  const target = user.toLowerCase();
  const norm = (s) => (s || '').replace(/\s+/g, ' ').trim().toLowerCase();
  const isAdd = (b) => {
    const t = norm(b.textContent), a = norm(b.getAttribute('aria-label'));
    return ['add', 'ajouter'].includes(t) || b.getAttribute('aria-pressed') === 'false'
      || a === 'add' || a === 'ajouter' || a.startsWith('add @') || a.startsWith('ajouter @');
  };
  const isRemove = (b) => {
    const t = norm(b.textContent), a = norm(b.getAttribute('aria-label'));
    return ['remove', 'retirer', 'supprimer'].includes(t) || b.getAttribute('aria-pressed') === 'true'
      || a === 'remove' || a === 'retirer' || a.startsWith('remove @') || a.startsWith('retirer @');
  };
  const scope = document.querySelector('[role="dialog"]') || document.body;
  const cells = [...scope.querySelectorAll('[data-testid="UserCell"], [role="listitem"]')];
  const candidates = cells.length ? cells : [...scope.querySelectorAll('a[href]')].map((a) => a.closest('div')).filter(Boolean);
  for (const cell of candidates) {
    const links = [...cell.querySelectorAll('a[href]')];
    const matchesLink = links.some((a) => {
      const h = (a.getAttribute('href') || '').replace(/^https?:\/\/[^/]+/, '').split(/[?#]/)[0].replace(/^\/+|\/+$/g, '');
      return h.toLowerCase() === target;
    });
    const matchesAt = new RegExp(`@${target.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![a-z0-9_])`, 'i').test(cell.textContent || '');
    if (!matchesLink && !matchesAt) continue;
    const buttons = [...cell.querySelectorAll('button, [role="button"]')];
    for (const b of buttons) {
      if (isAdd(b)) { b.setAttribute('data-x-mcp-member-btn', 'add'); return 'add'; }
      if (isRemove(b)) { b.setAttribute('data-x-mcp-member-btn', 'remove'); return 'remove'; }
    }
  }
  return null;
}"#;

/// A line of the list picker: a checkbox, or in the newer interface an Add / Remove button.
const CHOICE: &str = r#"[role="checkbox"], [role="dialog"] button[aria-pressed]"#;

/// `(el)`: the text of the picker's line that `el` ticks.
const ROW_TEXT: &str = r#"(el) => {
  const row = el.hasAttribute('aria-pressed') ? el.parentElement : el;
  return row.textContent || '';
}"#;

/// `(el, name)`: does the picker's line of `el` show exactly `name`? Its button does not count.
const ROW_HAS_NAME: &str = r#"(el, name) => {
  const button = el.hasAttribute('aria-pressed');
  const norm = (s) => s.replace(/\s+/g, ' ').trim().toLowerCase();
  const text = (n) => n.nodeType === 3 ? n.nodeValue
    : n.nodeName === 'IMG' ? n.getAttribute('alt') || ''
    : Array.from(n.childNodes, text).join('');
  const row = button ? el.parentElement : el;
  return [row, ...row.querySelectorAll('*')]
    .some((n) => !(button && el.contains(n)) && norm(text(n)) === norm(name));
}"#;

/// Walks an X API payload and collects the objects that are lists, once each.
fn extract_lists(json: &Value, base: &str, out: &mut Vec<XList>) {
    match json {
        Value::Array(items) => items.iter().for_each(|v| extract_lists(v, base, out)),
        Value::Object(map) => match as_list(map, base) {
            Some(list) => match out.iter_mut().find(|l| l.id == list.id) {
                Some(known) => known.member_count = known.member_count.or(list.member_count),
                None => out.push(list),
            },
            None => map.values().for_each(|v| extract_lists(v, base, out)),
        },
        _ => {}
    }
}

fn as_list(map: &serde_json::Map<String, Value>, base: &str) -> Option<XList> {
    let name = map.get("name")?.as_str().filter(|n| !n.is_empty())?;
    // The newer interface calls it `accessibility`.
    let mode = match map.get("mode") {
        Some(mode) => mode,
        None if map.get("__typename")? == "List" => map.get("accessibility")?,
        None => return None,
    };
    let mode = mode.as_str()?;
    if !["public", "private"]
        .iter()
        .any(|m| mode.eq_ignore_ascii_case(m))
    {
        return None;
    }
    // `id` may be an opaque GraphQL key; only the numeric form is usable in a URL.
    let id = ["id_str", "rest_id", "id"]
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
        member_count: map.get("member_count").and_then(Value::as_u64).or_else(|| {
            map.get("members_context")
                .and_then(Value::as_str)
                .and_then(leading_count)
        }),
        mode: mode.to_owned(),
        id,
    })
}

/// The number starting "1,234 members". `None` for a rounded one such as "1.2K members".
fn leading_count(text: &str) -> Option<u64> {
    let end = text.find(char::is_alphabetic).unwrap_or(text.len());
    let (number, rest) = text.split_at(end);
    let word = rest.split_whitespace().next().unwrap_or("");
    if ["k", "m"].iter().any(|s| word.eq_ignore_ascii_case(s)) {
        return None;
    }
    let digits: String = number
        .chars()
        .filter(|c| *c != ',' && !c.is_whitespace())
        .collect();
    digits.parse().ok()
}

/// Id of the list X says it has created.
fn created_list_id(responses: &[ResponseBody], base: &str) -> Option<String> {
    let mut lists = Vec::new();
    for response in responses {
        if let Ok(body) = serde_json::from_str::<Value>(&response.body)
            && let Some(data) = body.get("data")
        {
            extract_lists(data, base, &mut lists);
        }
    }
    lists.pop().map(|l| l.id)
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
            "(el) => el.checked === true || el.getAttribute('aria-checked') === 'true' \
             || el.getAttribute('aria-pressed') === 'true'",
            Value::Null,
        )
        .await
}

const PICKER_ATTEMPTS: usize = 4;
/// What the lists page shows once its data has arrived, or carries if it came with it.
const LIST_CELL: &str = r#"[data-testid="listCell"], [data-testid="emptyState"]"#;

fn check_fields(name: Option<&str>, description: Option<&str>) -> Result<()> {
    if name.is_some_and(|n| n.is_empty() || n.chars().count() > 25) {
        bail!("le nom d'une liste doit faire de 1 à 25 caractères");
    }
    if description.is_some_and(|d| d.chars().count() > 100) {
        bail!("la description d'une liste est limitée à 100 caractères");
    }
    Ok(())
}

impl XScraper {
    /// Reads the lists from X's own API responses: the page's markup does not expose their ids.
    pub async fn user_lists(&self) -> Result<Vec<XList>> {
        self.require_session().await?;
        // Les listes sont celles du compte connecté, jamais d'un autre : chaque compte a les siennes.
        let handle = self.signed_in_handle().await?;
        let path = format!("/{handle}/lists");
        let url = format!("{}{path}", self.base);
        let responses = self
            .page
            .capture_responses(&[&url, "list"], async {
                self.goto(&path).await?;
                let ready = format!("{LIST_CELL}, {}, {}", web::DATA, web::LIST_SHOWN);
                self.settle(&ready, secs(8), 250, 500).await;
                // On x-web, the document already carries the lists; only scroll when needed.
                let embedded_ready = self
                    .page
                    .find(Sel::css(format!("{}, {}", web::DATA, web::LIST_SHOWN)))
                    .await?
                    .is_some();
                if !embedded_ready {
                    self.human_scroll().await?;
                    self.pause(600, 1200).await;
                }
                Ok(())
            })
            .await?;
        self.check_page().await?;
        let mut payloads: Vec<Value> = responses
            .iter()
            .filter_map(|r| serde_json::from_str(&r.body).ok())
            .collect();
        // The newer interface asks nothing: the page comes with its lists.
        payloads.extend(web::payloads(&responses, &url, "ListsManagement"));
        if payloads.is_empty() {
            let ui = self.interface().await;
            bail!(
                "X n'a fourni aucune donnée sur la page des listes de @{handle} (interface {})",
                ui.as_deref().unwrap_or("non reconnue")
            );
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
        check_fields(Some(name), Some(description))?;
        self.require_session().await?;
        self.open_list_form().await?;

        let field = [Sel::css(NAME_FIELD)];
        let field = self
            .expect_first("champ du nom de la liste", secs(45), &field)
            .await?;
        self.refuse_cookies().await?;
        field.fill(name).await?;
        // A page still starting up may reset what was just written.
        self.pause(1000, 2000).await;
        if value_of(&field).await? != name {
            field.fill(name).await?;
        }
        if !description.is_empty() {
            let field = self.page.find(DESCRIPTION_FIELD).await?;
            field
                .context("champ de description introuvable")?
                .fill(description)
                .await?;
        }
        if private {
            let toggle = self
                .private_toggle()
                .await?
                .context("case « privée » introuvable")?;
            if !is_ticked(&toggle).await? {
                self.flip(&toggle, true).await?;
                if !is_ticked(&toggle).await? {
                    bail!("impossible de rendre la liste privée, elle n'a pas été créée");
                }
            }
        }
        self.pause(500, 1000).await;

        let next = match self.poll(secs(5), || self.next_button()).await? {
            Some(button) => button,
            None => {
                // Some X builds only enable Next after a fresh input event on the name field.
                field.click().await?;
                field.fill(name).await?;
                self.poll(secs(5), || self.next_button())
                    .await?
                    .context("bouton Suivant introuvable ou désactivé, liste non créée")?
            }
        };
        let action = format!("création de la liste « {name} »");
        let mut shown = None;
        let responses = self
            .page
            .capture_responses(&["/CreateList", "/ListCreate"], async {
                self.submit(&next, &action).await?;
                shown = self
                    .poll(secs(15), || async {
                        Ok(list_id_in(&self.page.url().await?).map(str::to_owned))
                    })
                    .await
                    .unwrap_or(None);
                Ok(())
            })
            .await?;
        if let Some(id) = shown.or_else(|| created_list_id(&responses, &self.base)) {
            return Ok(id);
        }
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusée par X : {why}");
        }
        Err(self.unconfirmed(&action).await)
    }

    /// Clicks the "private" box. The newer interface forwards that click to a hidden input as a
    /// synthetic event, which Obscura does not act upon: the input is then clicked itself.
    async fn flip(&self, toggle: &Element, ticked: bool) -> Result<()> {
        toggle.click().await?;
        self.pause(300, 600).await;
        if is_ticked(toggle).await? != ticked {
            toggle
                .call::<()>(
                    "(el) => el.parentElement.querySelector('input[type=checkbox]')?.click()",
                    Value::Null,
                )
                .await?;
            self.pause(300, 600).await;
        }
        Ok(())
    }

    /// The "private" box of the list form. The newer interface draws its own, and hides the
    /// real input from use.
    async fn private_toggle(&self) -> Result<Option<Element>> {
        for css in [
            r#"input[type="checkbox"]"#,
            r#"[role="dialog"] [role="checkbox"]"#,
        ] {
            for toggle in self.page.find_all(css).await? {
                if toggle.attr("aria-hidden").await?.as_deref() != Some("true") {
                    return Ok(Some(toggle));
                }
            }
        }
        Ok(None)
    }

    /// Opened directly: X reads `/i/lists` as the lists of a user named "i", which stays empty.
    /// When X sends that address back home, the form is reached from the account's lists page.
    async fn open_list_form(&self) -> Result<()> {
        self.goto("/i/lists/create").await?;
        let arrived = || async {
            let home = self
                .page
                .url()
                .await?
                .trim_end_matches('/')
                .ends_with("/home");
            Ok((home || self.page.find(NAME_FIELD).await?.is_some()).then_some(()))
        };
        // The form, or X sending us home: what follows handles either, and neither.
        let _ = self.poll(secs(8), arrived).await;
        self.pause(500, 1000).await;
        // Not `dismiss_overlays`: its Escape would close the form this address opens.
        self.refuse_cookies().await?;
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
            let link = [Sel::css(r#"a[href="/i/lists/create"]"#)];
            let what = "bouton de nouvelle liste";
            self.expect_first(what, secs(20), &link).await?;
            self.pause(800, 1500).await;
            self.dismiss_overlays().await?;
            self.click_found(what, secs(5), || self.page.find_first(&link))
                .await?;
        }
        Ok(())
    }

    async fn next_button(&self) -> Result<Option<Element>> {
        for css in [
            r#"[data-testid="NextButton"]"#,
            r#"[data-testid="listCreateNextButton"]"#,
            r#"[aria-label="Next"]"#,
            r#"[aria-label="Suivant"]"#,
            r#"[aria-label="Create"]"#,
            r#"[aria-label="Créer"]"#,
        ] {
            if let Some(button) = self.page.find(css).await?
                && usable(&button).await?
            {
                return Ok(Some(button));
            }
        }
        if let Some(button) = self
            .labelled_button(&self.body().await?, &["Next", "Suivant", "Create", "Créer"])
            .await?
        {
            return Ok(Some(button));
        }
        if let Some(button) = self
            .page
            .find(r#"[role="dialog"] button[type="submit"]"#)
            .await?
            && usable(&button).await?
        {
            return Ok(Some(button));
        }
        Ok(None)
    }

    pub async fn delete_list(&self, list_id: &str) -> Result<()> {
        let id = valid_id(list_id)?;
        self.require_session().await?;
        let delete = ["Delete List", "Supprimer la liste"].map(|text| Sel::text(BUTTON, text));
        self.goto(&format!("/i/lists/{id}/info")).await?;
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
        self.pause(800, 1500).await;
        button.click().await?;
        self.pause(500, 1000).await;
        let confirm = self
            .expect("confirmation de suppression", secs(5), || {
                self.confirm_button(&["Delete", "Supprimer"])
            })
            .await?;
        self.require_list_page(id).await?;
        let action = format!("suppression de la liste {id}");
        let mut left = false;
        let responses = self
            .page
            .capture_responses(&["/DeleteList", "/ListDelete"], async {
                self.submit(&confirm, &action).await?;
                // X leaves the page of a deleted list, but losing the session also leaves it.
                let gone = || async {
                    let state = self.state().await?;
                    Ok((state.signed_in && list_id_in(&state.url) != Some(id)).then_some(()))
                };
                left = matches!(self.poll(secs(10), gone).await, Ok(Some(())));
                Ok(())
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusée par X : {why}");
        }
        if left || api_accepted(&responses) {
            return Ok(());
        }
        Err(self.unconfirmed(&action).await)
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
        let (list_id, name) = self.resolve_list(list).await?;
        if self.is_own_handle(user).await {
            let id = self.require_list_id(list_id, &name).await?;
            return self.set_membership_via_list(user, &id, true).await;
        }
        match self.set_membership(user, &name, true).await {
            Ok(()) => Ok(()),
            Err(error) if self.should_fallback_to_list_page(&error).await => {
                tracing::debug!("fallback page de liste pour @{user} : {error:#}");
                let id = self.require_list_id(list_id, &name).await?;
                self.set_membership_via_list(user, &id, true).await
            }
            Err(error) => Err(error),
        }
    }

    pub async fn remove_user_from_list(&self, username: &str, list: &str) -> Result<()> {
        let user = valid_username(username)?;
        self.require_session().await?;
        let (list_id, name) = self.resolve_list(list).await?;
        if self.is_own_handle(user).await {
            let id = self.require_list_id(list_id, &name).await?;
            return self.set_membership_via_list(user, &id, false).await;
        }
        match self.set_membership(user, &name, false).await {
            Ok(()) => Ok(()),
            Err(error) if self.should_fallback_to_list_page(&error).await => {
                tracing::debug!("fallback page de liste pour @{user} : {error:#}");
                let id = self.require_list_id(list_id, &name).await?;
                self.set_membership_via_list(user, &id, false).await
            }
            Err(error) => Err(error),
        }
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
        check_fields(name, description)?;
        self.require_session().await?;
        self.open_edit_form(id).await?;
        // Let the current values arrive before changing any: saving earlier would blank them.
        let field = self.page.find(NAME_FIELD).await?;
        let field = field.context("formulaire de la liste introuvable, rien n'a été modifié")?;
        let filled = || async { Ok((!value_of(&field).await?.is_empty()).then_some(())) };
        self.expect("valeurs actuelles de la liste", secs(20), filled)
            .await?;
        self.pause(1000, 2000).await;
        let mut changed = false;
        for (css, value) in [(NAME_FIELD, name), (DESCRIPTION_FIELD, description)] {
            let Some(value) = value else { continue };
            let target = self.page.find(css).await?;
            let target = target.context("champ de la liste introuvable, rien n'a été modifié")?;
            if value_of(&target).await? == value {
                continue;
            }
            changed = true;
            target.fill(value).await?;
            self.pause(300, 600).await;
            if value_of(&target).await? != value {
                bail!("le champ n'a pas pris la valeur, rien n'a été modifié");
            }
        }
        if let Some(private) = private {
            let toggle = self
                .private_toggle()
                .await?
                .context("case « privée » introuvable, rien n'a été modifié")?;
            if is_ticked(&toggle).await? != private {
                changed = true;
                self.flip(&toggle, private).await?;
                if is_ticked(&toggle).await? != private {
                    bail!("impossible de changer la confidentialité, rien n'a été modifié");
                }
            }
        }
        // X keeps its Save button disabled when there is nothing to save.
        if !changed {
            return self.unchanged();
        }
        let labels = ["Done", "Terminé", "OK", "Save", "Enregistrer"];
        let done = self
            .labelled_button(&self.body().await?, &labels)
            .await?
            .context("bouton de validation introuvable, rien n'a été modifié")?;
        let action = format!("modification de la liste {id}");
        let responses = self
            .page
            .capture_responses(&["/UpdateList", "/ListUpdate"], self.submit(&done, &action))
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusée par X : {why}");
        }
        if api_accepted(&responses) {
            return Ok(());
        }
        // Without an answer from the API, the form closing is the confirmation.
        let closed = || async {
            let open = self.page.find(NAME_FIELD).await?.is_some();
            Ok((!open && !self.state().await?.signed_out).then_some(()))
        };
        if responses.is_empty() && matches!(self.poll(secs(15), closed).await, Ok(Some(()))) {
            return Ok(());
        }
        Err(self.unconfirmed(&action).await)
    }

    /// From the list's page as the older interface has it, else by the form's own address.
    async fn open_edit_form(&self, id: &str) -> Result<()> {
        self.goto(&format!("/i/lists/{id}")).await?;
        let edit = [Sel::css(format!(r#"a[href="/i/lists/{id}/info"]"#))];
        match self.poll(secs(10), || self.page.find_first(&edit)).await? {
            Some(link) => link.click().await?,
            None => {
                self.check_session().await?;
                self.goto(&format!("/i/lists/{id}/info")).await?;
            }
        }
        let field = [Sel::css(NAME_FIELD)];
        self.expect_first("formulaire de la liste (la vôtre ?)", secs(30), &field)
            .await?;
        Ok(())
    }

    /// Adds users one by one. Uses the list's Manage members search box when available (faster,
    /// and works for adding our own account), falling back to each user's profile menu otherwise.
    /// One failure does not stop the batch; X limiting requests or closing the session does, and
    /// the remaining users are reported as failed.
    pub async fn bulk_add_users(&self, usernames: &[String], list: &str) -> Result<BatchResult> {
        self.require_session().await?;
        let (list_id, name) = self.resolve_list(list).await?;
        // Fast path: when a numeric list_id is known and we have multiple users, try opening the
        // list's Manage members -> Suggested search box once and add everyone from there.
        if usernames.len() > 1
            && let Some(ref id) = list_id
            && self.open_manage_members_search(id).await.is_ok()
        {
            let mut result = BatchResult::default();
            for (i, username) in usernames.iter().enumerate() {
                if i > 0 {
                    self.pause(1200, 2500).await;
                }
                let added = tokio::time::timeout(secs(45), async {
                    self.toggle_member_in_search(valid_username(username)?, true)
                        .await
                })
                .await
                .unwrap_or_else(|_| Err(anyhow!("délai dépassé, état inconnu : vérifiez sur X")));
                let Err(error) = added else {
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
            return Ok(result);
        }
        let mut result = BatchResult::default();
        for (i, username) in usernames.iter().enumerate() {
            if i > 0 {
                self.pause(2000, 4000).await;
            }
            // A deadline of its own: one slow profile must not lose what the batch already did.
            let added = tokio::time::timeout(secs(80), async {
                let user = valid_username(username)?;
                if self.is_own_handle(user).await {
                    let id = self.require_list_id(list_id.clone(), &name).await?;
                    return self.set_membership_via_list(user, &id, true).await;
                }
                match self.set_membership(user, &name, true).await {
                    Ok(()) => Ok(()),
                    Err(error) if self.should_fallback_to_list_page(&error).await => {
                        let id = self.require_list_id(list_id.clone(), &name).await?;
                        self.set_membership_via_list(user, &id, true).await
                    }
                    Err(error) => Err(error),
                }
            });
            let added = added
                .await
                .unwrap_or_else(|_| Err(anyhow!("délai dépassé, état inconnu : vérifiez sur X")));
            let Err(error) = added else {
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

    async fn is_own_handle(&self, user: &str) -> bool {
        self.state()
            .await
            .ok()
            .and_then(|s| s.handle)
            .is_some_and(|h| h.eq_ignore_ascii_case(user))
    }

    /// True when the profile-menu path failed simply because the `...` menu was absent (e.g. own
    /// account), and not because of auth or a profile notice (suspended, missing, etc.).
    async fn should_fallback_to_list_page(&self, error: &anyhow::Error) -> bool {
        if error.is::<AuthError>() || error.is::<RateLimited>() {
            return false;
        }
        let msg = format!("{error:#}");
        msg.contains("menu du profil") && self.state().await.is_ok_and(|s| s.notice.is_none())
    }

    /// Resolves `list` into `(optional numeric id, display name)`.
    async fn resolve_list(&self, list: &str) -> Result<(Option<String>, String)> {
        let list = list.trim();
        if list.is_empty() {
            bail!("liste non précisée");
        }
        if valid_id(list).is_err() {
            return Ok((None, list.to_owned()));
        }
        let lists = self.user_lists().await?;
        let found = lists
            .iter()
            .find(|l| l.id == list)
            .or_else(|| lists.iter().find(|l| l.name.trim() == list));
        found
            .map(|l| (Some(l.id.clone()), l.name.clone()))
            .with_context(|| format!("liste {list} absente de vos listes"))
    }

    /// Ensures we have the numeric id of a list (looking up `user_lists` if only its name was given).
    async fn require_list_id(&self, id: Option<String>, name: &str) -> Result<String> {
        if let Some(id) = id {
            return Ok(id);
        }
        let lists = self.user_lists().await?;
        lists
            .into_iter()
            .find(|l| l.name.trim().eq_ignore_ascii_case(name.trim()))
            .map(|l| l.id)
            .with_context(|| format!("liste « {name} » absente de vos listes"))
    }

    /// Adds or removes `user` via the list's own "Manage members" page (works for self-add).
    async fn set_membership_via_list(&self, user: &str, list_id: &str, member: bool) -> Result<()> {
        if member {
            self.open_manage_members_search(list_id).await?;
            self.toggle_member_in_search(user, true).await
        } else {
            self.open_manage_members_dialog(list_id).await?;
            self.toggle_member_in_current_view(user, false).await
        }
    }

    /// Opens the "Manage members" dialog from `/i/lists/{list_id}/info` (or `/i/lists/{list_id}`).
    async fn open_manage_members_dialog(&self, list_id: &str) -> Result<()> {
        self.goto(&format!("/i/lists/{list_id}/info")).await?;
        let manage_labels = ["Manage members", "Gérer les membres"];
        let find_manage = || async {
            if let Some(link) = self
                .page
                .find(Sel::css(format!(r#"a[href="/i/lists/{list_id}/members"]"#)))
                .await?
                && usable(&link).await?
            {
                return Ok(Some(link));
            }
            let names: Vec<String> = manage_labels.iter().map(|s| (*s).to_owned()).collect();
            self.exact(r#"a, button, [role="button"], [role="link"]"#, &names)
                .await
        };
        let manage = match self.poll(secs(8), find_manage).await? {
            Some(el) => el,
            None => {
                self.check_session().await?;
                self.goto(&format!("/i/lists/{list_id}")).await?;
                let edit = [
                    Sel::css(format!(r#"a[href="/i/lists/{list_id}/info"]"#)),
                    Sel::css(r#"a[href$="/info"]"#),
                    Sel::css(r#"[aria-label="Edit List"]"#),
                    Sel::css(r#"[aria-label="Modifier la liste"]"#),
                ];
                self.expect_first("bouton Modifier la liste", secs(10), &edit)
                    .await?
                    .click()
                    .await?;
                self.expect("option Gérer les membres", secs(10), find_manage)
                    .await?
            }
        };
        self.refuse_cookies().await?;
        manage.click().await?;
        self.pause(600, 1200).await;
        Ok(())
    }

    /// Opens the "Manage members" -> "Suggested" search box where any account (including self)
    /// can be searched and added.
    async fn open_manage_members_search(&self, list_id: &str) -> Result<()> {
        // Classic X supports navigating straight to `/members/suggested`.
        self.goto(&format!("/i/lists/{list_id}/members/suggested"))
            .await?;
        if self
            .poll(secs(5), || self.page.find(MEMBER_SEARCH))
            .await?
            .is_some()
        {
            return Ok(());
        }
        self.open_manage_members_dialog(list_id).await?;
        if self
            .poll(secs(3), || self.page.find(MEMBER_SEARCH))
            .await?
            .is_some()
        {
            return Ok(());
        }
        // Switch to the "Suggested" / "Suggestions" tab to reveal the search input.
        let tabs: Vec<String> = ["Suggested", "Suggestions"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if let Some(tab) = self
            .exact(r#"[role="tab"], a, button, [role="button"]"#, &tabs)
            .await?
        {
            tab.click().await?;
            self.pause(600, 1200).await;
        }
        self.expect_first(
            "champ de recherche de membres de la liste",
            secs(10),
            &[Sel::css(MEMBER_SEARCH)],
        )
        .await?;
        Ok(())
    }

    /// Searches `@user` in the currently open Manage members search input and adds/removes them.
    async fn toggle_member_in_search(&self, user: &str, member: bool) -> Result<()> {
        let input = self
            .expect_first(
                "champ de recherche de membres",
                secs(8),
                &[Sel::css(MEMBER_SEARCH)],
            )
            .await?;
        input.fill("").await?;
        self.pause(200, 400).await;
        input.fill(user).await?;
        self.pause(800, 1500).await;
        self.toggle_member_in_current_view(user, member).await
    }

    /// Finds `@user` in the currently visible Manage members view and clicks Add / Remove.
    async fn toggle_member_in_current_view(&self, user: &str, member: bool) -> Result<()> {
        let state = self
            .expect(
                &format!("ligne de @{user} dans la gestion des membres"),
                secs(10),
                || async {
                    self.page
                        .call::<Option<String>>(FIND_MEMBER_BUTTON, json!(user))
                        .await
                },
            )
            .await?;
        let wanted_before = if member { "add" } else { "remove" };
        let wanted_after = if member { "remove" } else { "add" };
        if state == wanted_after {
            return self.unchanged();
        }
        let button = self
            .page
            .find("[data-x-mcp-member-btn]")
            .await?
            .with_context(|| format!("bouton {wanted_before} introuvable pour @{user}"))?;
        let action = if member {
            format!("ajout de @{user} à la liste")
        } else {
            format!("retrait de @{user} de la liste")
        };
        let marks = [
            "/ListAddMember",
            "/ListRemoveMember",
            "/ListMemberAdd",
            "/ListMemberRemove",
        ];
        let mut flipped = false;
        let responses = self
            .page
            .capture_responses(&marks, async {
                self.submit(&button, &action).await?;
                flipped = self
                    .poll(secs(8), || async {
                        let now: Option<String> =
                            self.page.call(FIND_MEMBER_BUTTON, json!(user)).await?;
                        Ok(
                            (now.as_deref() == Some(wanted_after) || (!member && now.is_none()))
                                .then_some(()),
                        )
                    })
                    .await
                    .ok()
                    .flatten()
                    .is_some();
                Ok(())
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusé par X : {why}");
        }
        if api_accepted(&responses) || (responses.is_empty() && flipped) {
            return Ok(());
        }
        Err(self.unconfirmed(&action).await)
    }

    /// Opens, from a profile, the dialog that ticks the lists the account belongs to.
    async fn open_list_picker(&self, user: &str) -> Result<()> {
        self.goto(&format!("/{user}")).await?;
        let what = format!("menu du profil @{user}");
        let more = || self.profile_menu();
        let loaded = self.expect(&what, secs(10), more).await;
        if let Err(e) = loaded {
            if e.is::<AuthError>() || self.state().await.is_ok_and(|s| s.notice.is_some()) {
                return Err(e);
            }
            self.page.reload().await?;
            self.expect(&what, secs(10), more).await?;
        }
        self.pause(800, 1500).await;
        self.human_scroll().await?;
        self.dismiss_overlays().await?;
        self.click_found(&what, secs(5), more).await?;
        self.click_found("option Ajouter/retirer des listes", secs(5), || {
            self.list_picker_entry(user)
        })
        .await?;
        self.expect_first("choix des listes", secs(10), &[Sel::css(CHOICE)])
            .await?;
        Ok(())
    }

    async fn list_picker_entry(&self, user: &str) -> Result<Option<Element>> {
        let older = r#"[data-testid="addRemoveFromLists"]"#;
        if let Some(entry) = self.page.find(older).await? {
            return Ok(Some(entry));
        }
        // Whole names only: the menu also has "View Lists".
        let names = [
            "Add/remove from Lists".to_owned(),
            format!("Add/remove @{user} from Lists"),
            "Ajouter/retirer des listes".to_owned(),
            "Ajouter/supprimer des listes".to_owned(),
            format!("Ajouter/retirer @{user} des listes"),
            "Lists".to_owned(),
            "Listes".to_owned(),
        ];
        if let Some(entry) = self.exact(MENU_ITEM, &names).await? {
            return Ok(Some(entry));
        }
        self.page.find(r#"a[href*="add_member"]"#).await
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
            return self.unchanged();
        }
        // Without a Save button, ticking the box is what submits the change.
        let action = if member {
            format!("ajout de @{user} à « {list} »")
        } else {
            format!("retrait de @{user} de « {list} »")
        };
        // The older interface's operations, then the newer one's.
        let marks = [
            "/ListAddMember",
            "/ListRemoveMember",
            "/ListMemberAdd",
            "/ListMemberRemove",
        ];
        let mut shown = false;
        let responses = self
            .page
            .capture_responses(&marks, async {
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
        if api_accepted(&responses) || (responses.is_empty() && shown) {
            return Ok(());
        }
        Err(self.unconfirmed(&action).await)
    }

    /// Saves the choice if X asks for it; true once the page confirms the change.
    async fn finish_membership(&self, checkbox: &Element, member: bool) -> Result<bool> {
        let ticked = || async { Ok((is_ticked(checkbox).await? == member).then_some(())) };
        if self.poll(secs(5), ticked).await?.is_none() {
            return Ok(false);
        }
        self.pause(500, 1000).await;
        // The newer interface's buttons apply at once.
        let immediate = checkbox.attr("aria-pressed").await?.is_some();
        let save = match self.page.find(r#"[data-testid="fileListSave"]"#).await? {
            Some(button) => Some(button),
            None if immediate => None,
            None => {
                self.labelled_button(&self.body().await?, &["Save", "Enregistrer"])
                    .await?
            }
        };
        if let Some(save) = save {
            save.click().await?;
            let closed = || async { Ok(self.page.find(CHOICE).await?.is_none().then_some(())) };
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
            let mut boxes = self.page.find_all(CHOICE).await?;
            let mut found = Vec::new();
            for (i, checkbox) in boxes.iter().enumerate() {
                if checkbox.call(ROW_HAS_NAME, json!(name)).await? {
                    found.push(i);
                }
            }
            match found[..] {
                [i] => return Ok(Some(boxes.swap_remove(i))),
                [] => {}
                _ => bail!("plusieurs listes s'appellent « {name} »"),
            }
            let Some(last) = boxes.last() else { break };
            let text: String = last.call(ROW_TEXT, Value::Null).await?;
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
    fn lists_of_the_newer_interface() {
        let payload = json!({"data": {
            "lists": [{"__typename": "List", "accessibility": "Private", "id": "TGlzdDoyMTM4",
                       "rest_id": "2138446894301098033", "members_context": "1 member", "name": "x-mcp"}],
            "user": {"__typename": "User", "rest_id": "5", "name": "n", "accessibility": "Public"},
        }});
        let mut lists = Vec::new();
        extract_lists(&payload, "https://x.com", &mut lists);
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].id, "2138446894301098033");
        assert_eq!(lists[0].mode, "Private");
        assert_eq!(lists[0].member_count, Some(1));
        assert_eq!(leading_count("1,234 members"), Some(1234));
        assert_eq!(leading_count("1.2K members"), None);
        assert_eq!(leading_count("12 k membres"), None);

        let answer = ResponseBody {
            url: String::new(),
            body: json!({"data": {"list_create_v2": {"list": {"__typename": "List",
                "rest_id": "9", "name": "n", "accessibility": "Public"}}}})
            .to_string(),
        };
        assert_eq!(created_list_id(&[answer], "b").as_deref(), Some("9"));
    }

    #[test]
    fn list_urls() {
        assert_eq!(list_id_in("https://x.com/i/lists/12/info?a=1"), Some("12"));
        assert_eq!(list_id_in("https://x.com/i/lists/123?x"), Some("123"));
        assert_eq!(list_id_in("https://x.com/a/lists"), None);
        assert_eq!(list_id_in("https://x.com/i/lists/create"), None);
    }
}
