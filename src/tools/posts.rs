//! Tools that publish: tweet, reply, quote.
use super::{
    Registrar, XTools, adds,
    run::{already, done, now},
    validate,
};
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
    let text = |description: &str| describe(description, zod::string());
    let content = |what| {
        text(&format!(
            "{what}, 280 caractères au maximum comme X les compte (un lien vaut 23, un emoji ou \
             un caractère CJK vaut 2)"
        ))
    };
    let id = |what| text(&format!("ID numérique du tweet {what} (pas son URL)"));
    registrar
        .tool(
            "post_x_tweet",
            adds("Publier un tweet", false),
            "Publie un tweet sur le compte connecté, avec une image ou vidéo facultative, et \
             renvoie son URL. La publication est réelle, publique et immédiate : n'envoyez que \
             le texte exact voulu par l'utilisateur. L'envoi n'a pas été essayé en réel avec la \
             nouvelle interface de X (l'ancienne le refusait à ce navigateur). En cas d'erreur \
             « état inconnu », vérifiez sur X avant de recommencer, pour ne pas publier deux fois.",
            zod::object()
                .field("content", content("Texte du tweet"))
                .opt(
                    "media_path",
                    text(
                        "Chemin absolu, sur la machine du serveur, d'une image ou vidéo à joindre",
                    ),
                ),
            XTools::post_x_tweet,
        )
        .tool(
            "reply_to_x_tweet",
            adds("Répondre à un tweet", false),
            "Répond publiquement à un tweet et renvoie l'URL de la réponse. Envoi non essayé en \
             réel avec la nouvelle interface de X : après une erreur « état inconnu », vérifiez \
             sur X avant de recommencer.",
            zod::object()
                .field("tweet_id", id("auquel répondre"))
                .field("content", content("Texte de la réponse")),
            XTools::reply_to_x_tweet,
        )
        .tool(
            "quote_x_tweet",
            adds("Citer un tweet", false),
            "Cite un tweet (repost avec commentaire) et renvoie l'URL de la citation. Envoi non \
             essayé en réel avec la nouvelle interface de X : après une erreur « état inconnu », \
             vérifiez sur X avant de recommencer.",
            zod::object()
                .field("tweet_id", id("à citer"))
                .field("content", content("Commentaire à ajouter")),
            XTools::quote_x_tweet,
        )
        .tool(
            "delete_x_tweet",
            adds("Supprimer un tweet", true).destructive(true),
            "Supprime définitivement un tweet ou une réponse du compte connecté. Irréversible : \
             confirmez l'ID avec l'utilisateur. Non essayé en réel.",
            zod::object().field("tweet_id", id("à supprimer")),
            XTools::delete_x_tweet,
        )
        .tool(
            "pin_x_tweet",
            adds("Épingler un tweet", true),
            "Épingle un de vos tweets en haut de votre profil (remplace l'éventuel tweet déjà \
             épinglé).",
            zod::object().field("tweet_id", id("à épingler")),
            XTools::pin_x_tweet,
        )
        .tool(
            "unpin_x_tweet",
            adds("Désépingler un tweet", true),
            "Désépingle un tweet actuellement épinglé sur votre profil.",
            zod::object().field("tweet_id", id("à désépingler")),
            XTools::unpin_x_tweet,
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
                "status": "CONFIRMED",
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

    async fn pin_x_tweet(&self, p: DeleteTweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            let unchanged = self
                .write(ct, async |x| {
                    x.pin_tweet(id).await?;
                    Ok(x.was_unchanged())
                })
                .await?;
            Ok(already(done("pin_tweet", "tweet_id", id), unchanged))
        };
        self.respond("pin_x_tweet", result.await)
    }

    async fn unpin_x_tweet(&self, p: DeleteTweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            let unchanged = self
                .write(ct, async |x| {
                    x.unpin_tweet(id).await?;
                    Ok(x.was_unchanged())
                })
                .await?;
            Ok(already(done("unpin_tweet", "tweet_id", id), unchanged))
        };
        self.respond("unpin_x_tweet", result.await)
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
