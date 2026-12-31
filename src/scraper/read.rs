//! Reading timelines, and telling an empty one from a page that failed to load.
use super::*;
use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::HashSet;

/// Rounds without any new tweet after which the end of the timeline is assumed.
const STALLED_ROUNDS: u32 = 4;

#[derive(Debug, Deserialize)]
struct RawTweet {
    id: String,
    handle: String,
    name: String,
    content: String,
    avatar: Option<String>,
    time: Option<String>,
    media: Vec<String>,
}

impl RawTweet {
    /// `None` for tweets without text (media only) or without a usable identity.
    fn into_item(self, base: &str) -> Option<TweetItem> {
        let id = valid_id(&self.id).ok()?.to_owned();
        if self.content.is_empty() || matches!(self.handle.as_str(), "" | "i" | "search") {
            return None;
        }
        let shown = self
            .time
            .as_deref()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.to_utc());
        Some(TweetItem {
            title: self.content.chars().take(50).collect(),
            url: format!("{base}/{}/status/{id}", self.handle),
            timestamp: shown
                .or_else(|| snowflake_time(&id))
                .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true)),
            author_name: if self.name.is_empty() {
                self.handle.clone()
            } else {
                self.name
            },
            author_handle: self.handle,
            author_avatar: self.avatar,
            media: self.media,
            content: self.content,
            id,
        })
    }
}

/// Creation time encoded in a tweet id. Ids issued before November 2010 are plain counters.
fn snowflake_time(id: &str) -> Option<DateTime<Utc>> {
    const FIRST_SNOWFLAKE: u64 = 29_700_859_247;
    let id: u64 = id.parse().ok().filter(|id| *id >= FIRST_SNOWFLAKE)?;
    DateTime::from_timestamp_millis((id >> 22) as i64 + 1_288_834_974_657)
}

/// Percent-encodes a query-string value.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Un problème de session reste tel quel ; tout autre échec de la recherche est expliqué : X
/// refuse souvent la recherche à un navigateur sans fenêtre, alors que les autres lectures passent.
fn search_error(error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<AuthError>().is_some() {
        return error;
    }
    error.context(
        "recherche X indisponible : X la refuse parfois à ce navigateur (contrôle anti-bot) ; \
         scrape_x_profile, scrape_x_list et scrape_x_home restent utilisables",
    )
}

impl XScraper {
    pub async fn search(&self, query: &str, limit: usize) -> Result<Timeline> {
        if query.trim().is_empty() {
            bail!("la recherche est vide");
        }
        self.require_session().await?;
        self.timeline(&format!("/search?q={}&f=live", encode(query)), limit)
            .await
            .map_err(search_error)
    }

    /// Public: works without a session.
    pub async fn profile(&self, username: &str, limit: usize) -> Result<Timeline> {
        self.timeline(&format!("/{}", valid_username(username)?), limit)
            .await
    }

    pub async fn list_timeline(&self, list_id: &str, limit: usize) -> Result<Timeline> {
        let id = valid_id(list_id)?;
        self.require_session().await?;
        self.timeline(&format!("/i/lists/{id}"), limit).await
    }

    pub async fn home(&self, limit: usize) -> Result<Timeline> {
        self.require_session().await?;
        self.timeline("/home", limit).await
    }

    pub async fn notifications(&self, mentions_only: bool, limit: usize) -> Result<Timeline> {
        self.require_session().await?;
        let path = if mentions_only {
            "/notifications/mentions"
        } else {
            "/notifications"
        };
        self.timeline(path, limit).await
    }

    /// Reads a tweet, its parent context (`ancestors`), and its comments (`replies`).
    /// Calling this on any reply's id navigates deeper into replies-to-replies.
    pub async fn tweet_thread(&self, tweet_id: &str, limit: usize) -> Result<TweetThread> {
        let id = valid_id(tweet_id)?;
        self.goto(&format!("/i/web/status/{id}")).await?;
        let mut all = Vec::new();
        if self.wait_for_tweets().await? {
            self.pause(500, 1000).await;
            all = self.collect_thread(limit + 10).await?;
        }
        let title = self.page.title().await?;
        Ok(split_thread(all, id, limit, title))
    }

    async fn timeline(&self, path: &str, limit: usize) -> Result<Timeline> {
        self.goto(path).await?;
        let mut tweets = Vec::new();
        if self.wait_for_tweets().await? {
            self.pause(500, 1000).await;
            tweets = self.collect(limit).await?;
        }
        Ok(Timeline {
            tweets,
            title: self.page.title().await?,
        })
    }

    /// `false` when X says there is nothing to show; an error when it shows anything else.
    async fn wait_for_tweets(&self) -> Result<bool> {
        let mut deadline = Instant::now() + secs(30);
        let mut seen = 0;
        let mut reloaded = false;
        loop {
            let state = self.state().await;
            let expired = Instant::now() >= deadline;
            match state {
                Ok(PageState {
                    notice: Some(notice),
                    tweets,
                    ..
                }) if tweets == 0
                    || notice.kind.auth_state().is_some()
                    || notice.kind == NoticeKind::Challenge =>
                {
                    seen += 1;
                    if expired || seen >= notice.patience() {
                        return if notice.kind == NoticeKind::Empty {
                            Ok(false)
                        } else {
                            Err(notice.error())
                        };
                    }
                }
                Ok(state) if state.tweets > 0 => return Ok(true),
                // X's "Error" page is usually passing: load it once more.
                Ok(state) if !reloaded && state.title.ends_with("/ Error") => {
                    reloaded = true;
                    self.pause(2000, 3000).await;
                    self.page.reload().await?;
                    deadline = Instant::now() + secs(30);
                }
                Ok(state) if expired => {
                    bail!(
                        "ni tweet ni message reconnu après 30 s (page « {} », {})",
                        state.title,
                        state.url
                    )
                }
                Err(e) if expired => return Err(e),
                _ => seen = 0,
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Scrolls until `limit` tweets are read or nothing new appears.
    async fn collect(&self, limit: usize) -> Result<Vec<TweetItem>> {
        let mut tweets = Vec::new();
        let mut seen = HashSet::new();
        let mut stalled = 0;
        for _ in 0..limit + 10 {
            let mut progress = false;
            for raw in self
                .page
                .call::<Vec<RawTweet>>(js::EXTRACT, Value::Null)
                .await?
            {
                if seen.insert(raw.id.clone()) {
                    progress = true;
                    tweets.extend(raw.into_item(&self.base));
                }
            }
            stalled = if progress { 0 } else { stalled + 1 };
            if tweets.len() >= limit || stalled >= STALLED_ROUNDS {
                break;
            }
            self.page.scroll_by(1200).await?;
            self.pause(1000, 1800).await;
        }
        tweets.truncate(limit);
        Ok(tweets)
    }

    /// Like `collect`, but also expands "Show replies" / "Show more replies" buttons.
    async fn collect_thread(&self, max_items: usize) -> Result<Vec<TweetItem>> {
        let mut tweets = Vec::new();
        let mut seen = HashSet::new();
        let mut stalled = 0;
        let expand_labels = [
            "Show replies",
            "Show more replies",
            "Show additional replies",
            "Afficher les réponses",
            "Afficher plus de réponses",
        ];
        for _ in 0..max_items + 10 {
            let mut progress = false;
            for raw in self
                .page
                .call::<Vec<RawTweet>>(js::EXTRACT, Value::Null)
                .await?
            {
                if seen.insert(raw.id.clone()) {
                    progress = true;
                    tweets.extend(raw.into_item(&self.base));
                }
            }
            if tweets.len() >= max_items {
                break;
            }
            let mut expanded = false;
            for label in expand_labels {
                if let Some(button) = self.page.find(Sel::text(BUTTON, label)).await?
                    && button.is_visible().await.unwrap_or(false)
                {
                    let _ = button.click().await;
                    self.pause(800, 1400).await;
                    expanded = true;
                    break;
                }
            }
            stalled = if progress || expanded { 0 } else { stalled + 1 };
            if stalled >= STALLED_ROUNDS {
                break;
            }
            self.page.scroll_by(1200).await?;
            self.pause(1000, 1800).await;
        }
        tweets.truncate(max_items);
        Ok(tweets)
    }
}

fn split_thread(all: Vec<TweetItem>, focal_id: &str, limit: usize, title: String) -> TweetThread {
    if let Some(pos) = all.iter().position(|t| t.id == focal_id) {
        let mut iter = all.into_iter();
        let ancestors: Vec<_> = iter.by_ref().take(pos).collect();
        let tweet = iter.next();
        let replies: Vec<_> = iter.take(limit).collect();
        TweetThread {
            ancestors,
            tweet,
            replies,
            title,
        }
    } else {
        let replies: Vec<_> = all.into_iter().take(limit).collect();
        TweetThread {
            ancestors: Vec::new(),
            tweet: None,
            replies,
            title,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn search_error_explains_but_keeps_auth_errors() {
        let other = search_error(anyhow::anyhow!("ni tweet ni message reconnu"));
        assert!(format!("{other:#}").contains("recherche X indisponible"));
        let auth = anyhow::Error::new(AuthError::new(AuthState::Expired));
        assert!(!format!("{auth:#}").contains("indisponible"));
        assert!(search_error(auth).downcast_ref::<AuthError>().is_some());
    }

    use super::*;

    fn raw(id: &str, content: &str) -> RawTweet {
        RawTweet {
            id: id.into(),
            handle: "NASA".into(),
            name: String::new(),
            content: content.into(),
            avatar: None,
            time: None,
            media: vec![],
        }
    }

    #[test]
    fn time_from_snowflake() {
        let time = snowflake_time("1541815603606036480").unwrap();
        assert_eq!(time.timestamp_millis(), 367_597_485_448 + 1_288_834_974_657);
        assert_eq!(
            time.to_rfc3339_opts(SecondsFormat::Millis, true),
            "2022-06-28T16:07:40.105Z"
        );
        assert!(snowflake_time("20").is_none());
    }

    #[test]
    fn items() {
        let item = raw("1541815603606036480", &"é".repeat(60))
            .into_item("https://x.com")
            .unwrap();
        assert_eq!(item.title.chars().count(), 50);
        assert_eq!(item.url, "https://x.com/NASA/status/1541815603606036480");
        assert_eq!(item.author_name, "NASA");
        assert_eq!(item.timestamp.as_deref(), Some("2022-06-28T16:07:40.105Z"));
        assert!(raw("abc", "x").into_item("").is_none());
        assert!(raw("123", "").into_item("").is_none());

        let mut shown = raw("1541815603606036480", "x");
        shown.time = Some("2024-01-02T03:04:05.000Z".into());
        assert_eq!(
            shown.into_item("").unwrap().timestamp.as_deref(),
            Some("2024-01-02T03:04:05.000Z")
        );
    }

    #[test]
    fn query_encoding() {
        assert_eq!(encode("a b&c#é"), "a%20b%26c%23%C3%A9");
    }

    #[test]
    fn thread_splits_ancestors_focal_and_replies() {
        let items: Vec<_> = ["10", "20", "30", "40", "50"]
            .into_iter()
            .map(|id| raw(id, "hi").into_item("https://x.com").unwrap())
            .collect();
        let thread = split_thread(items, "20", 2, "Thread".into());
        assert_eq!(thread.ancestors.len(), 1);
        assert_eq!(thread.ancestors[0].id, "10");
        assert_eq!(thread.tweet.as_ref().unwrap().id, "20");
        let reply_ids: Vec<_> = thread.replies.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(reply_ids, ["30", "40"]);
    }
}
