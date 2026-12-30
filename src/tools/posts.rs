//! Tools that publish: tweet, reply, quote.
use super::{Registrar, XTools, adds, lists::done, run::now, validate};
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct PostParams {
    content: String,
    media_path: Option<String>,
}

/// Reply or quote.
#[derive(Deserialize)]
struct RespondParams {
    tweet_id: String,
    content: String,
}

#[derive(Deserialize)]
struct DeleteTweetParams {
    tweet_id: String,
}

pub fn register(registrar: Registrar) -> Registrar {
    let text = |description| describe(description, zod::string());
    registrar
        .tool(
            "post_x_tweet",
            adds("Publier un tweet", false),
            "Publie un tweet sur le compte connecté, avec une image ou vidéo facultative, et \
             renvoie son URL vérifiée. 280 caractères au maximum. La publication est réelle et \
             immédiate : ne publiez que du contenu exact et voulu par l'utilisateur.",
            zod::object()
                .field("content", text("Texte du tweet, 280 caractères au maximum"))
                .opt(
                    "media_path",
                    text("Chemin absolu d'une image ou vidéo à joindre"),
                ),
            XTools::post_x_tweet,
        )
        .tool(
            "reply_to_x_tweet",
            adds("Répondre à un tweet", false),
            "Répond publiquement à un tweet et renvoie l'URL de la réponse. 280 caractères au \
             maximum.",
            zod::object()
                .field("tweet_id", text("ID numérique du tweet auquel répondre"))
                .field("content", text("Texte de la réponse")),
            XTools::reply_to_x_tweet,
        )
        .tool(
            "quote_x_tweet",
            adds("Citer un tweet", false),
            "Cite un tweet (repost avec commentaire) et renvoie l'URL de la citation. 280 \
             caractères au maximum.",
            zod::object()
                .field("tweet_id", text("ID numérique du tweet à citer"))
                .field("content", text("Commentaire à ajouter")),
            XTools::quote_x_tweet,
        )
        .tool(
            "delete_x_tweet",
            adds("Supprimer un tweet", true).destructive(true),
            "Supprime définitivement un tweet ou une réponse appartenant au compte connecté.",
            zod::object().field("tweet_id", text("ID numérique du tweet à supprimer")),
            XTools::delete_x_tweet,
        )
}

impl XTools {
    async fn post_x_tweet(&self, p: PostParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let content = validate::tweet(&p.content)?;
            let media = p.media_path.as_deref().filter(|path| !path.is_empty());
            let media = media.map(validate::media).transpose()?;
            let url = self
                .write(ct, async |x| x.send_tweet(content, media).await)
                .await?;
            Ok(json!({
                "success": true,
                "url": url,
                "fixup_url": fixup_url(&url),
                "action": "post_tweet",
                "has_media": media.is_some(),
                "status": "VERIFIED_IN_PROD",
                "timestamp": now(),
            }))
        };
        self.respond("post_x_tweet", result.await)
    }

    async fn reply_to_x_tweet(&self, p: RespondParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            let content = validate::tweet(&p.content)?;
            let url = self.write(ct, async |x| x.reply(id, content).await).await?;
            Ok(posted("reply_tweet", id, &url))
        };
        self.respond("reply_to_x_tweet", result.await)
    }

    async fn quote_x_tweet(&self, p: RespondParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            let content = validate::tweet(&p.content)?;
            let url = self.write(ct, async |x| x.quote(id, content).await).await?;
            Ok(posted("quote_tweet", id, &url))
        };
        self.respond("quote_x_tweet", result.await)
    }

    async fn delete_x_tweet(&self, p: DeleteTweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            self.write(ct, async |x| x.delete_tweet(id).await).await?;
            Ok(done("delete_tweet", "tweet_id", id))
        };
        self.respond("delete_x_tweet", result.await)
    }
}

fn posted(action: &str, tweet_id: &str, url: &str) -> Value {
    json!({
        "success": true,
        "url": url,
        "action": action,
        "tweet_id": tweet_id,
        "timestamp": now(),
    })
}

/// fixupx.com serves the same tweet with better embeds on Discord and Telegram.
fn fixup_url(url: &str) -> String {
    url.replacen("://x.com/", "://fixupx.com/", 1)
        .replacen("://twitter.com/", "://fixupx.com/", 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixup_url_changes_only_the_host() {
        assert_eq!(
            fixup_url("https://x.com/a/status/1"),
            "https://fixupx.com/a/status/1"
        );
        assert_eq!(
            fixup_url("https://twitter.com/a/status/1"),
            "https://fixupx.com/a/status/1"
        );
    }
}
