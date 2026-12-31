//! The inbound bridge: mentions of the account are posted to a webhook, to wake an agent.
//! Anyone can mention an account, so only authors the user listed get through.
use super::{XTools, run::Access};
use crate::{config::WatchConfig, types::TweetItem};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{collections::VecDeque, path::Path, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// Deliveries per check: a flood of mentions must not become a flood of agent turns.
const MAX_PER_CHECK: usize = 5;
/// Mentions remembered as handled.
const MAX_SEEN: usize = 500;
const READ_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Default)]
struct Seen(VecDeque<String>);

impl Seen {
    /// `None` before the first check ever.
    fn load(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok().map(Self)
    }

    fn save(&self, path: &Path) -> Result<()> {
        std::fs::write(path, serde_json::to_string(&self.0)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    fn add(&mut self, id: &str) {
        self.0.push_back(id.to_owned());
        while self.0.len() > MAX_SEEN {
            self.0.pop_front();
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.0.iter().any(|seen| seen == id)
    }
}

/// The webhook address as it may be logged: its credentials, query and fragment can hold a token.
fn loggable(url: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(url) else {
        return "URL invalide".into();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

fn handle(name: &str) -> String {
    name.trim().trim_start_matches('@').to_lowercase()
}

/// The new mentions to deliver, oldest first. The others that are new are marked as seen.
fn pick<'a>(
    mentions: &'a [TweetItem],
    seen: &mut Seen,
    allow: &[String],
    own: Option<&str>,
) -> Vec<&'a TweetItem> {
    let own = own.map(handle);
    let mut picked = Vec::new();
    for mention in mentions.iter().rev() {
        if mention.id.is_empty() || seen.contains(&mention.id) {
            continue;
        }
        let author = handle(&mention.author_handle);
        let allowed = allow.iter().any(|a| a == "*" || handle(a) == author);
        if allowed && own.as_ref() != Some(&author) {
            if picked.len() < MAX_PER_CHECK {
                picked.push(mention);
            }
        } else {
            seen.add(&mention.id);
        }
    }
    picked
}

async fn deliver(client: &reqwest::Client, watch: &WatchConfig, mention: &TweetItem) -> Result<()> {
    let author = handle(&mention.author_handle);
    let mut request = client.post(&watch.url).json(&json!({
        "message": mention.content,
        "username": author,
        "userId": author,
        "channelId": mention.url,
        "tweetId": mention.id,
        "async": true,
    }));
    if let Some(token) = &watch.token {
        request = request.bearer_auth(token.as_str());
    }
    let response = request.send().await.map_err(reqwest::Error::without_url);
    let status = response
        .with_context(|| format!("envoi à {}", loggable(&watch.url)))?
        .status();
    let target = loggable(&watch.url);
    ensure!(status.is_success(), "{target} a répondu {status}");
    Ok(())
}

impl XTools {
    /// Runs until `stop`. Does nothing unless `X_WATCH_URL` is set.
    pub async fn watch_mentions(self: Arc<Self>, stop: CancellationToken) {
        let Some(watch) = self.config.watch.clone() else {
            return;
        };
        let client = match reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
        {
            Ok(client) => client,
            Err(error) => return tracing::error!("surveillance des mentions : {error}"),
        };
        tracing::info!(
            "surveillance des mentions toutes les {} s, vers {}",
            watch.interval.as_secs(),
            loggable(&watch.url)
        );
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                result = self.check_mentions(&client, &watch, &stop) => {
                    if let Err(error) = result {
                        tracing::warn!("surveillance des mentions : {error:#}");
                    }
                }
            }
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(watch.interval) => {}
            }
        }
    }

    async fn check_mentions(
        &self,
        client: &reqwest::Client,
        watch: &WatchConfig,
        stop: &CancellationToken,
    ) -> Result<()> {
        let timeline = self
            .on_x(Access::Read, READ_TIMEOUT, stop, async |x| {
                x.notifications(true, 20).await
            })
            .await?;
        let Some(mut seen) = Seen::load(&watch.seen_file) else {
            // What was there before the watch started is not news.
            let mut seen = Seen::default();
            timeline.tweets.iter().for_each(|t| seen.add(&t.id));
            return seen.save(&watch.seen_file);
        };
        let own = self.session.status().handle;
        for mention in pick(&timeline.tweets, &mut seen, &watch.allow, own.as_deref()) {
            // Left unseen on failure, to be delivered at the next check.
            deliver(client, watch, mention).await?;
            seen.add(&mention.id);
            seen.save(&watch.seen_file)?;
        }
        seen.save(&watch.seen_file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    fn mention(id: &str, author: &str) -> TweetItem {
        TweetItem {
            id: id.into(),
            title: String::new(),
            content: format!("salut {id}"),
            url: format!("https://x.com/{author}/status/{id}"),
            timestamp: None,
            author_handle: format!("@{author}"),
            author_name: author.into(),
            author_avatar: None,
            media: Vec::new(),
        }
    }

    #[test]
    fn only_new_mentions_from_listed_authors_get_through() {
        let mentions = [
            mention("4", "Me"),
            mention("3", "stranger"),
            mention("2", "Alice"),
            mention("1", "alice"),
        ];
        let mut seen = Seen::default();
        seen.add("1");
        let allow = ["@alice".to_owned(), "me".to_owned()];
        let picked = pick(&mentions, &mut seen, &allow, Some("me"));
        assert_eq!(picked.iter().map(|m| &m.id).collect::<Vec<_>>(), ["2"]);
        assert!(seen.contains("3") && seen.contains("4") && !seen.contains("2"));
        assert!(pick(&mentions, &mut Seen::default(), &[], None).is_empty());
    }

    #[test]
    fn the_webhook_address_is_logged_without_its_secrets() {
        assert_eq!(
            loggable("https://user:pass@host:8/hook?token=abc#x"),
            "https://host:8/hook"
        );
    }

    #[tokio::test]
    async fn a_mention_is_posted_with_the_token() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let watch = WatchConfig {
            url: format!("http://{}/send", listener.local_addr().unwrap()),
            token: Some("jeton".to_owned().into()),
            allow: vec!["*".into()],
            interval: Duration::from_secs(60),
            seen_file: "unused".into(),
        };
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !String::from_utf8_lossy(&request).contains("\"tweetId\":\"7\"") {
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0);
                request.extend_from_slice(&chunk[..read]);
            }
            let reply = b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n";
            stream.write_all(reply).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        deliver(&client, &watch, &mention("7", "Alice"))
            .await
            .unwrap();
        let request = server.await.unwrap();
        assert!(request.contains("authorization: Bearer jeton"), "{request}");
        assert!(request.contains("\"username\":\"alice\""), "{request}");
    }
}
