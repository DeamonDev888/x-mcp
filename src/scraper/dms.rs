//! Direct messages: listing conversations and sending a DM.
use super::*;
use std::collections::HashMap;

const DM_READY: &str = r#"[data-testid="conversation"], [data-testid="DM_Inbox_Empty_State"], [data-testid="emptyState"], a[href^="/messages/"]:not([href="/messages/compose"])"#;
const DM_PIN_PROMPT: &str =
    r#"input[name="passcode"], input[autocomplete="one-time-code"], [data-testid="pin-input"]"#;
const DM_COMPOSER: &str = r#"[data-testid="dmComposerTextInput"], textarea[placeholder*="message" i], [role="textbox"][contenteditable="true"]"#;
const DM_SEND: &str = r#"[data-testid="dmComposerSendButton"], button[aria-label="Send"], button[aria-label="Envoyer"]"#;

/// Extracts DM conversation rows from the DOM when X's inbox JSON wasn't captured.
const EXTRACT_DMS_DOM: &str = r#"(base) => {
  const rows = [...document.querySelectorAll('[data-testid="conversation"]')];
  const out = [];
  for (const row of rows) {
    const text = (row.innerText || row.textContent || '').replace(/\s+/g, ' ').trim();
    if (!text) continue;
    const link = row.querySelector('a[href*="/messages/"]') || row.closest('a[href*="/messages/"]');
    const href = link ? (link.getAttribute('href') || '') : '';
    const m = href.match(/\/messages\/([^/?#]+)/);
    const id = m ? m[1] : `dom-${out.length}`;
    const handles = [...text.matchAll(/@([A-Za-z0-9_]{1,15})/g)].map((x) => x[1]);
    const timeEl = row.querySelector('time[datetime]');
    const unread = !!row.querySelector('[data-testid="unreadIndicator"], [aria-label*="unread" i], [aria-label*="non lu" i]');
    out.push({
      conversation_id: id,
      url: m ? `${base}/messages/${id}` : `${base}/messages`,
      participants: [...new Set(handles)],
      last_message: text.slice(0, 300),
      timestamp: timeEl ? timeEl.getAttribute('datetime') : null,
      unread,
    });
  }
  return out;
}"#;

/// Parses classic X `inbox_initial_state` / `inbox_timeline` payloads into conversations.
fn extract_dms_from_payload(json: &Value, base: &str) -> Vec<DmConversation> {
    let root = json
        .get("inbox_initial_state")
        .or_else(|| json.get("inbox_timeline"))
        .unwrap_or(json);
    let Some(conversations) = root.get("conversations").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut users: HashMap<&str, String> = HashMap::new();
    if let Some(user_map) = root.get("users").and_then(Value::as_object) {
        for (uid, u) in user_map {
            if let Some(screen) = u.get("screen_name").and_then(Value::as_str) {
                users.insert(uid.as_str(), screen.to_owned());
            }
        }
    }
    let mut latest_msg: HashMap<&str, (String, Option<String>)> = HashMap::new();
    if let Some(entries) = root.get("entries").and_then(Value::as_array) {
        for entry in entries {
            let Some(msg) = entry.get("message") else {
                continue;
            };
            let Some(conv_id) = msg.get("conversation_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(text) = msg
                .pointer("/message_data/text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            else {
                continue;
            };
            let time = msg
                .get("time")
                .and_then(Value::as_str)
                .and_then(|ms| ms.parse::<i64>().ok())
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            latest_msg
                .entry(conv_id)
                .or_insert_with(|| (text.to_owned(), time));
        }
    }
    let mut out = Vec::new();
    for (id, conv) in conversations {
        let participants: Vec<String> = conv
            .get("participants")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("user_id").and_then(Value::as_str))
            .filter_map(|uid| users.get(uid).cloned())
            .collect();
        let (last_message, timestamp) = latest_msg
            .get(id.as_str())
            .cloned()
            .unwrap_or((String::new(), None));
        let unread = !conv
            .get("read_only")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && conv.get("max_entry_id").is_some()
            && conv.get("last_read_event_id") != conv.get("max_entry_id");
        out.push(DmConversation {
            conversation_id: id.clone(),
            url: format!("{base}/messages/{id}"),
            participants,
            last_message: (!last_message.is_empty()).then_some(last_message),
            timestamp,
            unread,
        });
    }
    out
}

impl XScraper {
    /// Lists recent DM conversations from `/messages`.
    pub async fn list_dms(&self, limit: usize) -> Result<Vec<DmConversation>> {
        self.require_session().await?;
        let responses = self
            .page
            .capture_responses(
                &[
                    "inbox_initial_state",
                    "inbox_timeline",
                    "DMInbox",
                    "dm/inbox",
                ],
                async {
                    self.goto("/messages").await?;
                    self.settle(DM_READY, secs(12), 400, 800).await;
                    Ok(())
                },
            )
            .await?;
        self.check_page().await?;
        self.check_dm_pin().await?;

        let mut conversations = Vec::new();
        for response in &responses {
            if let Ok(json) = serde_json::from_str::<Value>(&response.body) {
                for conv in extract_dms_from_payload(&json, &self.base) {
                    if !conversations
                        .iter()
                        .any(|c: &DmConversation| c.conversation_id == conv.conversation_id)
                    {
                        conversations.push(conv);
                    }
                }
            }
        }
        if conversations.is_empty() {
            let dom: Vec<DmConversation> = self
                .page
                .call(EXTRACT_DMS_DOM, json!(self.base))
                .await
                .unwrap_or_default();
            conversations = dom;
        }
        conversations.truncate(limit);
        Ok(conversations)
    }

    /// Sends a direct message to `@username` and returns the conversation URL.
    pub async fn send_dm(&self, username: &str, content: &str) -> Result<String> {
        let user = valid_username(username)?;
        let content = content.trim();
        if content.is_empty() {
            bail!("le message est vide");
        }
        if content.chars().count() > 10_000 {
            bail!("le message privé dépasse 10 000 caractères");
        }
        self.require_session().await?;

        self.goto(&format!("/{user}")).await?;
        let dm_button = || async {
            if let Some(btn) = self
                .page
                .find(r#"[data-testid="sendDMFromProfile"]"#)
                .await?
                && usable(&btn).await?
            {
                return Ok(Some(btn));
            }
            let labels = [
                "Message".to_owned(),
                "Envoyer un message".to_owned(),
                format!("Message @{user}"),
            ];
            self.exact(r#"main button, main a[role="button"]"#, &labels)
                .await
        };
        let button = self
            .expect(
                &format!("bouton Message sur le profil @{user} (ce compte accepte-t-il les DM ?)"),
                secs(15),
                dm_button,
            )
            .await?;
        self.dismiss_overlays().await?;
        button.click().await?;
        self.pause(600, 1200).await;
        self.check_dm_pin().await?;

        let composer = self
            .expect_first(
                "zone de rédaction de message privé",
                secs(15),
                &[Sel::css(DM_COMPOSER)],
            )
            .await?;
        self.check_dm_pin().await?;
        composer.click().await?;
        self.pause(300, 600).await;
        self.page
            .type_text(content, Duration::from_millis(30).mul_f64(self.pace))
            .await?;
        self.pause(400, 800).await;

        let send = self
            .expect_first(
                "bouton Envoyer le message privé",
                secs(8),
                &[Sel::css(DM_SEND)],
            )
            .await?;
        let action = format!("envoi du message privé à @{user}");
        let mut cleared = false;
        let responses = self
            .page
            .capture_responses(&["/dm/new", "new2.json", "DMMessageCreate"], async {
                self.submit(&send, &action).await?;
                let empty = || async {
                    let current: String = composer
                        .call(
                            "el => el.localName === 'textarea' ? el.value : (el.textContent || '')",
                            Value::Null,
                        )
                        .await
                        .unwrap_or_default();
                    Ok(current.trim().is_empty().then_some(()))
                };
                cleared = matches!(self.poll(secs(8), empty).await, Ok(Some(())));
                Ok(())
            })
            .await?;
        if let Some(why) = api_refusal(&responses) {
            bail!("{action} refusé par X : {why}");
        }
        let sent_ok = responses.iter().any(|r| {
            serde_json::from_str::<Value>(&r.body).is_ok_and(|b| {
                b.get("entries").is_some() || b.get("data").is_some_and(|d| !d.is_null())
            })
        });
        if sent_ok || (responses.is_empty() && cleared) {
            return self.page.url().await;
        }
        Err(self.unconfirmed(&action).await)
    }

    async fn check_dm_pin(&self) -> Result<()> {
        if self.page.find(DM_PIN_PROMPT).await?.is_some() {
            bail!(
                "les messages privés demandent un code PIN de chiffrement X : déverrouillez-les \
                 d'abord manuellement dans le navigateur"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inbox_initial_state() {
        let payload = json!({
            "inbox_initial_state": {
                "users": {
                    "10": { "screen_name": "alice" },
                    "20": { "screen_name": "bob" }
                },
                "conversations": {
                    "10-20": {
                        "participants": [{ "user_id": "10" }, { "user_id": "20" }],
                        "last_read_event_id": "1",
                        "max_entry_id": "2"
                    }
                },
                "entries": [
                    {
                        "message": {
                            "conversation_id": "10-20",
                            "time": "1700000000000",
                            "message_data": { "text": "Salut !" }
                        }
                    }
                ]
            }
        });
        let convs = extract_dms_from_payload(&payload, "https://x.com");
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].conversation_id, "10-20");
        assert_eq!(convs[0].participants, ["alice", "bob"]);
        assert_eq!(convs[0].last_message.as_deref(), Some("Salut !"));
        assert!(convs[0].unread);
    }
}
