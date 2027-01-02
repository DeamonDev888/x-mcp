//! Like, repost, follow.
use super::{
    Registrar, XTools, adds,
    run::{already, done},
    validate,
};
use crate::scraper::XScraper;
use anyhow::Result;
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

#[derive(Clone, Copy)]
enum Reaction {
    Like,
    Unlike,
    Repost,
    Unrepost,
    Bookmark,
    Unbookmark,
}

pub fn register(registrar: Registrar) -> Registrar {
    let tweet = || {
        let id = "ID numérique du tweet (dernier segment de son URL, pas l'URL)";
        zod::object().field("tweet_id", describe(id, zod::string()))
    };
    let user = || {
        let name = "Nom d'utilisateur (sans @, pas d'URL)";
        zod::object().field("username", describe(name, zod::string()))
    };
    registrar
        .tool(
            "like_x_tweet",
            adds("Aimer un tweet", true),
            "Aime un tweet. L'action est visible et influence les recommandations de X : \
             réservez-la à ce que l'utilisateur veut aimer.",
            tweet(),
            XTools::like_x_tweet,
        )
        .tool(
            "unlike_x_tweet",
            adds("Retirer un J'aime", true),
            "Retire le J'aime d'un tweet précédemment aimé.",
            tweet(),
            XTools::unlike_x_tweet,
        )
        .tool(
            "retweet_x_tweet",
            adds("Reposter un tweet", true),
            "Reposte un tweet sans commentaire (pour en ajouter un : quote_x_tweet).",
            tweet(),
            XTools::retweet_x_tweet,
        )
        .tool(
            "unretweet_x_tweet",
            adds("Annuler un repost", true),
            "Annule le repost d'un tweet.",
            tweet(),
            XTools::unretweet_x_tweet,
        )
        .tool(
            "bookmark_x_tweet",
            adds("Enregistrer un tweet en signet", true),
            "Ajoute un tweet aux signets privés du compte connecté pour y revenir plus tard.",
            tweet(),
            XTools::bookmark_x_tweet,
        )
        .tool(
            "unbookmark_x_tweet",
            adds("Retirer un tweet des signets", true),
            "Retire un tweet des signets du compte connecté.",
            tweet(),
            XTools::unbookmark_x_tweet,
        )
        .tool(
            "follow_x_user",
            adds("Suivre un compte", true),
            "Suit un compte X. Restez sous 5 nouveaux abonnements par heure, sinon X peut \
             restreindre le vôtre.",
            user(),
            XTools::follow_x_user,
        )
        .tool(
            "unfollow_x_user",
            adds("Ne plus suivre un compte", true),
            "Se désabonne d'un compte X.",
            user(),
            XTools::unfollow_x_user,
        )
}

impl XTools {
    async fn like_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        self.react("like_x_tweet", p, Reaction::Like, ct).await
    }

    async fn unlike_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        self.react("unlike_x_tweet", p, Reaction::Unlike, ct).await
    }

    async fn retweet_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        self.react("retweet_x_tweet", p, Reaction::Repost, ct).await
    }

    async fn unretweet_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        self.react("unretweet_x_tweet", p, Reaction::Unrepost, ct)
            .await
    }

    async fn bookmark_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        self.react("bookmark_x_tweet", p, Reaction::Bookmark, ct)
            .await
    }

    async fn unbookmark_x_tweet(&self, p: TweetParams, ct: &CancellationToken) -> CallToolResult {
        self.react("unbookmark_x_tweet", p, Reaction::Unbookmark, ct)
            .await
    }

    async fn react(
        &self,
        tool: &str,
        p: TweetParams,
        reaction: Reaction,
        ct: &CancellationToken,
    ) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            let act = async |x: &XScraper| -> Result<bool> {
                match reaction {
                    Reaction::Like => x.like(id).await?,
                    Reaction::Unlike => x.unlike(id).await?,
                    Reaction::Repost => x.retweet(id).await?,
                    Reaction::Unrepost => x.unretweet(id).await?,
                    Reaction::Bookmark => x.bookmark(id).await?,
                    Reaction::Unbookmark => x.unbookmark(id).await?,
                }
                Ok(x.was_unchanged())
            };
            let unchanged = self.write(ct, act).await?;
            let action = match reaction {
                Reaction::Like => "like_tweet",
                Reaction::Unlike => "unlike_tweet",
                Reaction::Repost => "retweet",
                Reaction::Unrepost => "unretweet",
                Reaction::Bookmark => "bookmark_tweet",
                Reaction::Unbookmark => "unbookmark_tweet",
            };
            Ok(already(done(action, "tweet_id", id), unchanged))
        };
        self.respond(tool, result.await)
    }

    async fn follow_x_user(&self, p: FollowParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            let act = async |x: &XScraper| -> Result<bool> {
                x.follow(username).await?;
                Ok(x.was_unchanged())
            };
            let unchanged = self.write(ct, act).await?;
            let value = done("follow_user", "username", username);
            Ok(already(value, unchanged))
        };
        self.respond("follow_x_user", result.await)
    }

    async fn unfollow_x_user(&self, p: FollowParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            let act = async |x: &XScraper| -> Result<bool> {
                x.unfollow(username).await?;
                Ok(x.was_unchanged())
            };
            let unchanged = self.write(ct, act).await?;
            let value = done("unfollow_user", "username", username);
            Ok(already(value, unchanged))
        };
        self.respond("unfollow_x_user", result.await)
    }
}
