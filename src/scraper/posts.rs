//! Posting. A post counts as sent only once X's toast gives its URL.
use super::*;
use chrono::Utc;
use std::path::Path;

// The second forms are those of X's newer front end: plain text areas, previews held in memory.
const TEXTAREA: &str =
    r#"[data-testid="tweetTextarea_0"], [role="dialog"] textarea, main textarea[aria-label]"#;
const PREVIEW: &str = r#"[data-testid="attachments"] img, [data-testid="attachments"] video, [data-testid="removeMedia"], img[src^="blob:"], video[src^="blob:"]"#;

/// Length as X counts it: a link is 23, most scripts outside Latin weigh 2 per character.
fn weight(word: &str) -> usize {
    let is_link = word.starts_with("https://") || word.starts_with("http://");
    if is_link && !word.contains(char::is_whitespace) {
        return 23;
    }
    word.chars().map(char_weight).sum()
}

fn char_weight(c: char) -> usize {
    match c as u32 {
        0..=4351 | 8192..=8205 | 8208..=8223 | 8242..=8247 => 1,
        _ => 2,
    }
}

/// Splits text that is too long for one post into parts numbered " (1/3)".
pub(crate) fn split_content(content: &str) -> Vec<String> {
    const POST: usize = 280;
    /// Leaves room for the numbering.
    const PART: usize = 265;

    let words: Vec<&str> = content.split(' ').collect();
    if words.iter().map(|w| weight(w)).sum::<usize>() + words.len() - 1 <= POST {
        return vec![content.to_owned()];
    }
    let mut parts = vec![String::new()];
    let mut used = 0;
    let mut push = |piece: &str, size: usize| {
        if used + size > PART {
            parts.push(String::new());
            used = 0;
        }
        parts.last_mut().unwrap().push_str(piece);
        used += size;
    };
    for word in words {
        if weight(word) > PART {
            for c in word.chars() {
                push(c.encode_utf8(&mut [0; 4]), char_weight(c));
            }
        } else {
            push(word, weight(word));
        }
        push(" ", 1);
    }
    let mut parts: Vec<String> = parts
        .iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    let total = parts.len();
    if total > 1 {
        for (i, part) in parts.iter_mut().enumerate() {
            part.push_str(&format!(" ({}/{total})", i + 1));
        }
    }
    parts
}

/// Text without whitespace or the invisible characters editors insert.
fn squash(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '\u{200b}' | '\u{feff}'))
        .collect()
}

fn is_duplicate(toast: &str) -> bool {
    let toast = toast.to_lowercase();
    ["already said that", "duplicate", "déjà dit", "doublon"]
        .iter()
        .any(|s| toast.contains(s))
}

/// X answering a creation with an empty result: accepted, and nothing created.
fn created_nothing(response: &ResponseBody) -> bool {
    serde_json::from_str::<Value>(&response.body).is_ok_and(|body| {
        body.pointer("/data/create_tweet/tweet_results")
            .and_then(Value::as_object)
            .is_some_and(serde_json::Map::is_empty)
    })
}

/// Id of the post X says it created.
fn created_id(responses: &[ResponseBody]) -> Option<String> {
    responses.iter().find_map(|r| {
        let body: Value = serde_json::from_str(&r.body).ok()?;
        let id = body.pointer("/data/create_tweet/tweet_results/result/rest_id")?;
        valid_id(id.as_str()?).ok().map(str::to_owned)
    })
}

fn status_id(url: &str) -> Option<&str> {
    valid_id(url.split("/status/").nth(1)?).ok()
}

/// Validates a reply or a quote; returns the tweet id.
fn checked<'a>(tweet_id: &'a str, content: &str) -> Result<&'a str> {
    if content.trim().is_empty() {
        bail!("le contenu est vide");
    }
    if split_content(content).len() > 1 {
        bail!("le contenu dépasse 280 caractères");
    }
    valid_id(tweet_id)
}

impl XScraper {
    /// Posts `content`, as a thread if it is too long. Returns the URL of the first post.
    pub async fn send_tweet(&self, content: &str, media: Option<&Path>) -> Result<String> {
        if let Some(path) = media.filter(|p| !p.is_file()) {
            bail!(
                "média introuvable, rien n'a été publié : {}",
                path.display()
            );
        }
        if content.trim().is_empty() && media.is_none() {
            bail!("le contenu est vide");
        }
        self.require_session().await?;

        let parts = split_content(content);
        self.goto("/compose/post").await?;
        let first = self.compose_and_post(&parts[0], media).await?;
        let mut last = first.clone();
        for (i, part) in parts.iter().enumerate().skip(1) {
            let sent = async {
                let parent = status_id(&last).context("URL du post précédent illisible")?;
                self.reply_to(parent, part).await
            };
            // Formatted, not wrapped: with the first post online this must not stay an `AuthError`.
            last = sent.await.map_err(|e| {
                anyhow!(
                    "fil interrompu à la partie {}/{} ; les précédentes sont en ligne, premier post : {first} ; cause : {e:#}",
                    i + 1,
                    parts.len()
                )
            })?;
        }
        Ok(first)
    }

    pub async fn reply(&self, tweet_id: &str, content: &str) -> Result<String> {
        let id = checked(tweet_id, content)?;
        self.require_session().await?;
        self.reply_to(id, content).await
    }

    async fn reply_to(&self, tweet_id: &str, content: &str) -> Result<String> {
        let article = self.open_tweet(tweet_id).await?;
        self.check_session().await?;
        first_in(
            &article,
            r#"[data-testid="reply"], [data-engagement-action="reply"] button"#,
        )
        .await?
        .context("bouton Répondre introuvable")?
        .click()
        .await?;
        self.compose_and_post(content, None).await
    }

    pub async fn quote(&self, tweet_id: &str, content: &str) -> Result<String> {
        let id = checked(tweet_id, content)?;
        self.require_session().await?;
        self.open_repost_menu(id).await?;
        let quote = menu_items(&["Quote", "Citer"]);
        self.expect_first("option Citer", secs(5), &quote)
            .await?
            .click()
            .await?;
        self.compose_and_post(content, None).await
    }

    /// The composer in a dialog if there is one: the page behind may hold another composer,
    /// with the same test ids.
    async fn composer(&self) -> Result<Element> {
        let started = Instant::now();
        self.expect("fenêtre de rédaction", secs(45), || async move {
            for dialog in self.page.find_all(r#"[role="dialog"]"#).await? {
                if first_in(&dialog, TEXTAREA).await?.is_some() {
                    return Ok(Some(dialog));
                }
            }
            if started.elapsed() > secs(10) && self.page.find(TEXTAREA).await?.is_some() {
                return self.body().await.map(Some);
            }
            Ok(None)
        })
        .await
    }

    async fn compose_and_post(&self, content: &str, media: Option<&Path>) -> Result<String> {
        let composer = self.composer().await?;
        self.refuse_cookies().await?;
        if let Some(path) = media {
            self.attach(&composer, path).await?;
        }
        if !content.trim().is_empty() {
            self.write(&composer, content).await?;
        }
        self.publish(&composer).await
    }

    async fn attach(&self, composer: &Element, path: &Path) -> Result<()> {
        let input = r#"input[type="file"]"#;
        let input = self
            .expect("champ d'envoi de média", secs(10), || {
                first_in(composer, input)
            })
            .await?;
        input.set_files(&[path]).await.context("envoi du média")?;
        if self
            .poll(secs(15), || first_in(composer, PREVIEW))
            .await?
            .is_none()
        {
            bail!(
                "X n'a pas affiché l'aperçu du média, rien n'a été publié ({})",
                path.display()
            );
        }
        // X processes the file; the Post button stays disabled meanwhile.
        self.pause(1000, 2000).await;
        Ok(())
    }

    async fn write(&self, composer: &Element, content: &str) -> Result<()> {
        let area = &first_in(composer, TEXTAREA)
            .await?
            .context("zone de texte introuvable")?;
        area.click().await?;
        self.pause(500, 1500).await;
        self.page
            .type_text(content, Duration::from_millis(50).mul_f64(self.pace))
            .await?;
        let expected = &squash(content);
        let held = self
            .poll(secs(15), || async move {
                // A text area holds what was typed in its value, an editor in its content.
                let typed: Option<String> = area
                    .call(
                        "el => el.localName === 'textarea' ? el.value : null",
                        Value::Null,
                    )
                    .await?;
                let text: String = match typed {
                    Some(typed) => typed,
                    None => area.call(js::TEXT, Value::Null).await?,
                };
                Ok((squash(&text) == *expected).then_some(()))
            })
            .await?;
        held.context("le texte saisi ne correspond pas au contenu demandé, rien n'a été publié")
    }

    /// Clicks Post exactly once and returns the URL given by the toast.
    async fn publish(&self, composer: &Element) -> Result<String> {
        self.pause(1000, 2000).await;
        // Stays disabled while media is processed.
        let button = self.poll(secs(60), || self.post_button(composer)).await?;
        let button = button.context("bouton Post introuvable ou désactivé, rien n'a été publié")?;
        self.before_submit().await?;

        // From here on the post may exist: no `?` until the outcome is known.
        let mut clicked = Ok(());
        let mut shown = None;
        let responses = self
            .page
            .capture_responses(&["/CreateTweet"], async {
                // A plain click: X's overlay can catch a click aimed at the button's position.
                clicked = button
                    .call::<()>("el => { el.click(); }", Value::Null)
                    .await;
                let deadline = Instant::now() + self.toast_timeout;
                while clicked.is_ok() && Instant::now() < deadline {
                    if let Ok(Some(toast)) = self.toast().await
                        && (is_duplicate(&toast.text) || toast.post.is_some())
                    {
                        shown = Some(toast);
                        break;
                    }
                    tokio::time::sleep(POLL).await;
                }
                Ok(())
            })
            .await
            .unwrap_or_default();
        if let Some(toast) = shown {
            if is_duplicate(&toast.text) {
                bail!("non publié : X signale un doublon (« {} »)", toast.text);
            }
            if let Some(path) = toast.post {
                return Ok(format!("{}{path}", self.base));
            }
        }
        if let Some(id) = created_id(&responses) {
            return Ok(format!("{}/i/web/status/{id}", self.base));
        }
        if responses.iter().any(created_nothing) {
            bail!(
                "X a reçu la demande mais n'a créé aucun post (refus silencieux de ce \
                 navigateur), rien n'a été publié"
            );
        }
        if let Some(why) = api_refusal(&responses) {
            bail!("X refuse la publication à ce navigateur, rien n'a été publié : {why}");
        }
        let mut details = String::new();
        if let Err(e) = clicked {
            details.push_str(&format!(" ; clic : {e:#}"));
        }
        if let Some(path) = self.save_failure().await {
            details.push_str(&format!(" ; capture : {}", path.display()));
        }
        let error = self
            .unconfirmed("publication (bouton Post cliqué, aucune URL reçue)")
            .await;
        Err(anyhow!("{error:#}{details}"))
    }

    async fn post_button(&self, composer: &Element) -> Result<Option<Element>> {
        for css in [
            r#"[data-testid="tweetButton"]"#,
            r#"[data-testid="tweetButtonInline"]"#,
        ] {
            for button in composer.find_all(css).await? {
                if usable(&button).await? {
                    return Ok(Some(button));
                }
            }
        }
        self.labelled_button(
            composer,
            &["Post", "Tweet", "Reply", "Publier", "Poster", "Répondre"],
        )
        .await
    }

    pub async fn delete_tweet(&self, tweet_id: &str) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        self.check_session().await?;
        let menu = r#"[data-testid="caret"], button[aria-haspopup="menu"][aria-label="More"], button[aria-haspopup="menu"][aria-label="Plus"]"#;
        first_in(&article, menu)
            .await?
            .context("menu du tweet introuvable")?
            .click()
            .await?;
        self.pause(400, 800).await;
        let delete_item = menu_items(&["Delete", "Supprimer"]);
        self.expect_first(
            "option Supprimer introuvable (ce tweet appartient-il à votre compte ?)",
            secs(5),
            &delete_item,
        )
        .await?
        .click()
        .await?;
        self.pause(400, 800).await;
        let confirm = self
            .expect("confirmation de suppression", secs(5), || {
                self.confirm_button(&["Delete", "Supprimer"])
            })
            .await?;
        let action = "suppression du tweet";
        let mut gone = false;
        let responses = self
            .page
            .capture_responses(&["/DeleteTweet", "/TweetDelete"], async {
                self.submit(&confirm, action).await?;
                let removed = || async {
                    if let Ok(Some(toast)) = self.toast().await {
                        let lower = toast.text.to_lowercase();
                        if lower.contains("deleted") || lower.contains("supprim") {
                            return Ok(Some(()));
                        }
                    }
                    // A lost session or an error page shows no tweet either.
                    let state = self.state().await?;
                    let failed = state.notice.is_some_and(|n| n.kind == NoticeKind::Error);
                    if !state.signed_in || failed {
                        return Ok(None);
                    }
                    Ok(self.find_tweet(id).await?.is_none().then_some(()))
                };
                gone = matches!(self.poll(secs(10), removed).await, Ok(Some(())));
                Ok(())
            })
            .await?;
        // X takes the tweet off the page at once, even when it then refuses.
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusée par X, le tweet est toujours en ligne : {why}");
        }
        if gone || api_accepted(&responses) {
            Ok(())
        } else {
            Err(self.unconfirmed(action).await)
        }
    }

    pub async fn pin_tweet(&self, tweet_id: &str) -> Result<()> {
        self.set_pin(tweet_id, true).await
    }

    pub async fn unpin_tweet(&self, tweet_id: &str) -> Result<()> {
        self.set_pin(tweet_id, false).await
    }

    async fn set_pin(&self, tweet_id: &str, pin: bool) -> Result<()> {
        let id = valid_id(tweet_id)?;
        self.require_session().await?;
        let article = self.open_tweet(id).await?;
        self.check_session().await?;
        let menu = r#"[data-testid="caret"], button[aria-haspopup="menu"][aria-label="More"], button[aria-haspopup="menu"][aria-label="Plus"]"#;
        first_in(&article, menu)
            .await?
            .context("menu du tweet introuvable")?
            .click()
            .await?;
        self.pause(400, 800).await;

        let pin_items = menu_items(&[
            "Pin to your profile",
            "Pin",
            "Épingler sur votre profil",
            "Épingler",
        ]);
        let unpin_items = menu_items(&[
            "Unpin from profile",
            "Unpin",
            "Désépingler du profil",
            "Désépingler",
        ]);
        let (wanted, opposite) = if pin {
            (&pin_items, &unpin_items)
        } else {
            (&unpin_items, &pin_items)
        };
        let target = match self.poll(secs(5), || self.page.find_first(wanted)).await? {
            Some(item) => item,
            None => {
                if self.page.find_first(opposite).await?.is_some() {
                    return self.unchanged();
                }
                let what = if pin {
                    "option Épingler introuvable (ce tweet appartient-il à votre compte ?)"
                } else {
                    "option Désépingler introuvable (ce tweet appartient-il à votre compte ?)"
                };
                return Err(self.not_found(what).await);
            }
        };
        target.click().await?;
        self.pause(400, 800).await;

        let confirm_labels: &[&str] = if pin {
            &["Pin", "Épingler"]
        } else {
            &["Unpin", "Désépingler"]
        };
        let confirm = self
            .expect("confirmation d'épinglage", secs(5), || {
                self.confirm_button(confirm_labels)
            })
            .await?;
        let action = if pin {
            "épinglage du tweet"
        } else {
            "désépinglage du tweet"
        };
        let endpoints: &[&str] = if pin {
            &["/PinTweet", "/TweetPin", "pin_tweet"]
        } else {
            &["/UnpinTweet", "/TweetUnpin", "unpin_tweet"]
        };
        let mut toast_ok = false;
        let responses = self
            .page
            .capture_responses(endpoints, async {
                self.submit(&confirm, action).await?;
                let confirmed = || async {
                    if let Ok(Some(toast)) = self.toast().await {
                        let lower = toast.text.to_lowercase();
                        let matched = if pin {
                            lower.contains("pinned") || lower.contains("épingl")
                        } else {
                            lower.contains("unpinned") || lower.contains("désépingl")
                        };
                        if matched {
                            return Ok(Some(()));
                        }
                    }
                    Ok(None)
                };
                toast_ok = matches!(self.poll(secs(8), confirmed).await, Ok(Some(())));
                Ok(())
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusé par X : {why}");
        }
        if toast_ok || api_accepted(&responses) {
            Ok(())
        } else {
            Err(self.unconfirmed(action).await)
        }
    }

    /// A screenshot, or the page's text where Obscura was built without rendering.
    async fn save_failure(&self) -> Option<PathBuf> {
        let name = format!("FAILED_REAL_SOURCE_{}", Utc::now().timestamp_millis());
        let image = self.failure_dir.join(format!("{name}.png"));
        let Err(no_image) = self.page.screenshot(&image).await else {
            return Some(image);
        };
        let path = self.failure_dir.join(format!("{name}.txt"));
        let saved = async {
            let text: String = self
                .page
                .call("() => document.body.textContent", Value::Null)
                .await?;
            std::fs::create_dir_all(&self.failure_dir)?;
            std::fs::write(&path, text)?;
            anyhow::Ok(())
        };
        match saved.await {
            Ok(()) => Some(path),
            Err(e) => {
                tracing::warn!("capture d'échec impossible : {no_image:#} ; texte : {e:#}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_creation_result_means_nothing_was_posted() {
        let answer = |body: &str| ResponseBody {
            url: String::new(),
            body: body.into(),
        };
        let empty = answer(r#"{"data":{"create_tweet":{"tweet_results":{}}}}"#);
        let done =
            answer(r#"{"data":{"create_tweet":{"tweet_results":{"result":{"rest_id":"7"}}}}}"#);
        assert!(created_nothing(&empty) && !created_nothing(&done));
        assert_eq!(created_id(&[empty]), None);
        assert_eq!(created_id(&[done]).as_deref(), Some("7"));
    }

    #[test]
    fn short_text_is_untouched() {
        let text = "ligne 1\n\nligne  2 ";
        assert_eq!(split_content(text), [text]);
        assert_eq!(split_content(&"a".repeat(280)).len(), 1);
        assert_eq!(
            split_content(&format!("voir https://e.com/{}", "a".repeat(400))).len(),
            1
        );
    }

    #[test]
    fn long_text_is_numbered_and_complete() {
        let words: Vec<String> = (0..150).map(|i| format!("mot{i}")).collect();
        let parts = split_content(&words.join(" "));
        let total = parts.len();
        assert!(total > 1);
        let mut rebuilt = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            assert!(weight(part) <= 280);
            let body = part.strip_suffix(&format!(" ({}/{total})", i + 1)).unwrap();
            rebuilt.extend(body.split(' ').map(str::to_owned));
        }
        assert_eq!(rebuilt, words);
    }

    #[test]
    fn oversized_words_are_cut() {
        let parts = split_content(&"é".repeat(600));
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| weight(p) <= 280 && p.starts_with('é')));
        assert_eq!(split_content(&"日".repeat(141)).len(), 2);
    }

    #[test]
    fn toasts_and_ids() {
        assert!(is_duplicate("Whoops! You already said that."));
        assert!(is_duplicate("Oups ! Vous avez déjà dit cela."));
        assert!(!is_duplicate("Your post was sent."));
        assert_eq!(status_id("https://x.com/a/status/42"), Some("42"));
        assert_eq!(status_id("https://x.com/a"), None);
        assert_eq!(squash("a b\n\u{feff}c"), "abc");
    }
}
