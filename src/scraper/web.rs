//! X's newer web interface ("x-web"), served to some accounts. It has no `data-testid`: controls
//! are found by their accessible name, and a page carries its own data as JSON in the document
//! instead of asking the API for it. The older interface stays supported alongside.
use super::*;

/// Opening tag of the chunks of data a page carries; attributes follow the name.
const STREAM: &str = r#"<script type="application/json" data-graphql-request-stream"#;

/// Present in a document that came with data.
pub(super) const DATA: &str = "script[data-graphql-request-stream]";

// The newer interface removes that data once the page is drawn, and its cells have no test id:
// these tell that an account or a list is on screen.
pub(super) const ACCOUNT_SHOWN: &str = r#"main button[aria-label^="Follow @"], main button[aria-label^="Following @"], main button[aria-label^="Unfollow @"], main button[aria-label^="Suivre @"], main button[aria-label^="Se désabonner"], main a[href="/settings/profile"]"#;
pub(super) const LIST_SHOWN: &str = r#"main a[href^="/i/lists/"]:not([href$="/create"])"#;

const DIALOG_BUTTON: &str = r#"[role="dialog"] button, [role="alertdialog"] button"#;

/// Which interface the page on screen is: `"classic"`, `"x-web <version>"`, or null.
const INTERFACE: &str = r#"() => {
  if (document.querySelector('[data-testid="SideNav_AccountSwitcher_Button"], [data-testid="AppTabBar_Home_Link"], [data-testid="primaryColumn"]')) return 'classic';
  const root = document.querySelector('[data-app-version]');
  return root ? 'x-web ' + root.getAttribute('data-app-version') : null;
}"#;

/// `(name, data)` of every query the page came with, from the HTML of the document.
pub(super) fn embedded(html: &str) -> Vec<(String, Value)> {
    let mut names: Vec<(u64, String)> = Vec::new();
    let mut found = Vec::new();
    for chunk in html.split(STREAM).skip(1) {
        let Some((_, rest)) = chunk.split_once('>') else {
            continue;
        };
        let Some((json, _)) = rest.split_once("</script>") else {
            continue;
        };
        let Ok(Value::Array(items)) = serde_json::from_str(json) else {
            continue;
        };
        for mut item in items {
            let Some(request) = item["requestId"].as_u64() else {
                continue;
            };
            if let Some(name) = item["name"].as_str() {
                names.push((request, name.to_owned()));
                continue;
            }
            let Some(data) = item.pointer_mut("/result/value/data") else {
                continue;
            };
            if let Some((_, name)) = names.iter().rev().find(|(id, _)| *id == request) {
                found.push((name.clone(), data.take()));
            }
        }
    }
    found
}

/// Whether the query `name` is the operation `operation` under either interface: `Following`
/// is also `followingQuery` and its `followingPaginationQuery`.
pub(super) fn is_operation(name: &str, operation: &str) -> bool {
    name.get(..operation.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(operation))
}

/// The API answers among `responses` as `{"data": …}` payloads: those of the requests made for
/// `operation`, and those the document at `page` came with.
pub(super) fn payloads(responses: &[ResponseBody], page: &str, operation: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for response in responses {
        let path = response.url.split(['?', '#']).next().unwrap_or("");
        if path.trim_end_matches('/') == page.trim_end_matches('/') {
            out.extend(
                embedded(&response.body)
                    .into_iter()
                    .filter(|(name, _)| is_operation(name, operation))
                    .map(|(_, data)| json!({ "data": data })),
            );
        } else if is_operation(path.rsplit('/').next().unwrap_or(""), operation) {
            out.extend(serde_json::from_str(&response.body).ok());
        }
    }
    out
}

impl XScraper {
    pub(super) async fn interface(&self) -> Option<String> {
        self.page.call(INTERFACE, Value::Null).await.ok().flatten()
    }

    /// What to say when something expected is not on a page that loaded.
    pub(super) async fn not_found(&self, what: &str) -> anyhow::Error {
        match self.interface().await {
            Some(ui) => anyhow!(
                "{what} : introuvable sur la page (interface {ui}) ; X l'a peut-être modifiée"
            ),
            None => anyhow!(
                "{what} : interface de X non reconnue (ni l'ancienne ni la nouvelle) ou page non chargée ; rien n'a été fait, mettez x-mcp à jour si cela persiste"
            ),
        }
    }

    /// First usable element matching `css` whose whole text or accessible name is one of
    /// `labels`, case apart. A substring will not do: "Unmute" contains "mute".
    pub(super) async fn exact(&self, css: &str, labels: &[String]) -> Result<Option<Element>> {
        let labels: Vec<String> = labels.iter().map(|l| l.to_lowercase()).collect();
        for element in self.page.find_all(css).await? {
            let named: bool = element
                .call(
                    r#"(el, labels) => {
  const norm = (s) => (s || '').replace(/\s+/g, ' ').trim().toLowerCase();
  return labels.includes(norm(el.getAttribute('aria-label'))) || labels.includes(norm(el.textContent));
}"#,
                    json!(labels),
                )
                .await?;
            if named && usable(&element).await? {
                return Ok(Some(element));
            }
        }
        Ok(None)
    }

    /// The button opening the menu of the profile on screen.
    pub(super) async fn profile_menu(&self) -> Result<Option<Element>> {
        if let Some(more) = self.page.find(r#"[data-testid="userActions"]"#).await? {
            return Ok(Some(more));
        }
        for button in self
            .page
            .find_all(r#"main button[aria-haspopup="menu"]"#)
            .await?
        {
            // Tweets have their own "More".
            let ours: bool = button
                .call(
                    "el => !el.closest('article') && ['More', 'Plus'].includes(el.getAttribute('aria-label'))",
                    Value::Null,
                )
                .await?;
            if ours {
                return Ok(Some(button));
            }
        }
        Ok(None)
    }

    /// The button of a confirmation dialog, in either interface.
    pub(super) async fn confirm_button(&self, labels: &[&str]) -> Result<Option<Element>> {
        if let Some(button) = self
            .page
            .find(r#"[data-testid="confirmationSheetConfirm"]"#)
            .await?
        {
            return Ok(Some(button));
        }
        let labels: Vec<String> = labels.iter().map(|l| (*l).to_owned()).collect();
        self.exact(DIALOG_BUTTON, &labels).await
    }

    /// Waits for what `find` yields and clicks it, looking again if X redrew it meanwhile: a
    /// click on a removed element does nothing. Not for a click that submits something.
    pub(super) async fn click_found<F, Fut>(
        &self,
        what: &str,
        timeout: Duration,
        find: F,
    ) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Option<Element>>>,
    {
        let mut attempts = 0;
        loop {
            let element = self.expect(what, timeout, &find).await?;
            match element.click().await {
                Err(e) if attempts < 4 && format!("{e:#}").contains("stale element") => {
                    attempts += 1;
                    self.pause(300, 600).await;
                }
                done => return done,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> String {
        [
            r#"<html><script type="application/json" data-graphql-request-stream="">"#,
            r#"[{"kind":0,"requestId":0,"name":"UserByScreenName"},{"kind":0,"requestId":1,"name":"followingQuery"}]</script>"#,
            r#"<script type="application/json" data-graphql-request-stream>"#,
            r#"[{"kind":1,"requestId":1,"result":{"value":{"data":{"b":2}}}},{"kind":1,"requestId":0,"result":{"value":{"data":{"a":1}}}}]</script></html>"#,
        ]
        .concat()
    }

    #[test]
    fn data_carried_by_a_page() {
        assert_eq!(
            embedded(&page()),
            [
                ("followingQuery".to_owned(), json!({"b": 2})),
                ("UserByScreenName".to_owned(), json!({"a": 1})),
            ]
        );
        assert!(embedded("<html></html>").is_empty());
    }

    #[test]
    fn payloads_of_both_interfaces() {
        let body = |url: &str, body: String| ResponseBody {
            url: url.into(),
            body,
        };
        let responses = [
            body("https://x.com/a/following", page()),
            body(
                "https://api.x.com/graphql/h/followingPaginationQuery?v=1",
                r#"{"data":{"c":3}}"#.into(),
            ),
            body(
                "https://api.x.com/graphql/h/whoToFollowListQuery",
                r#"{"data":{"d":4}}"#.into(),
            ),
        ];
        assert_eq!(
            payloads(&responses, "https://x.com/a/following", "Following"),
            [json!({"data": {"b": 2}}), json!({"data": {"c": 3}})]
        );
        assert!(!is_operation("userFollowersQuery", "Followers"));
    }
}
