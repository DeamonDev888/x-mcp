//! Like, repost, follow.
use super::{Registrar, XTools, adds, lists::done, validate};
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct TweetParams {
    tweet_id: String,
}

#[derive(Deserialize)]
struct FollowParams {
    username: String,
}

pub fn register(registrar: Registrar) -> Registrar {
    let one = |name, description| zod::object().field(name, describe(description, zod::string()));
    registrar
        .tool(
            "like_x_tweet",
            adds("Aimer un tweet", true),
            "Aime un tweet. L'action est visible et influence les recommandations de X : \
             réservez-la aux tweets réellement pertinents.",
            one("tweet_id", "ID numérique du tweet"),
            XTools::like_x_tweet,
        )
        .tool(
            "unlike_x_tweet",
            adds("Retirer un J'aime", true),
            "Retire le J'aime d'un tweet précédemment aimé.",
            one("tweet_id", "ID numérique du tweet"),
            XTools::unlike_x_tweet,
        )
        .tool(
            "retweet_x_tweet",
            adds("Reposter un tweet", true),
            "Reposte un tweet sans commentaire. Pour en ajouter un, utilisez quote_x_tweet.",
            one("tweet_id", "ID numérique du tweet à reposter"),
            XTools::retweet_x_tweet,
        )
        .tool(
            "unretweet_x_tweet",
            adds("Annuler un repost", true),
            "Annule le repost d'un tweet précédemment reposté.",
            one("tweet_id", "ID numérique du tweet"),
            XTools::unretweet_x_tweet,
        )
        .tool(
            "follow_x_user",
            adds("Suivre un compte", true),
            "Suit un utilisateur X. Ne dépassez pas 5 nouveaux abonnements par heure, sinon X \
             peut restreindre le compte.",
            one("username", "Nom d'utilisateur (sans @)"),
            XTools::follow_x_user,
        )
        .tool(
            "unfollow_x_user",
            adds("Ne plus suivre un compte", true),
            "Se désabonne d'un utilisateur X.",
            one("username", "Nom d'utilisateur (sans @)"),
            XTools::unfollow_x_user,
        )
}

impl XTools {
    async fn like_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            self.write(ct, async |x| x.like(id).await).await?;
            Ok(done("like_tweet", "tweet_id", id))
        };
        self.respond("like_x_tweet", result.await)
    }

    async fn unlike_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            self.write(ct, async |x| x.unlike(id).await).await?;
            Ok(done("unlike_tweet", "tweet_id", id))
        };
        self.respond("unlike_x_tweet", result.await)
    }

    async fn retweet_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            self.write(ct, async |x| x.retweet(id).await).await?;
            Ok(done("retweet", "tweet_id", id))
        };
        self.respond("retweet_x_tweet", result.await)
    }

    async fn unretweet_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            self.write(ct, async |x| x.unretweet(id).await).await?;
            Ok(done("unretweet", "tweet_id", id))
        };
        self.respond("unretweet_x_tweet", result.await)
    }

    async fn follow_x_user(&self, p: FollowParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            self.write(ct, async |x| x.follow(username).await).await?;
            Ok(done("follow_user", "username", username))
        };
        self.respond("follow_x_user", result.await)
    }

    async fn unfollow_x_user(&self, p: FollowParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            self.write(ct, async |x| x.unfollow(username).await).await?;
            Ok(done("unfollow_user", "username", username))
        };
        self.respond("unfollow_x_user", result.await)
    }
}
