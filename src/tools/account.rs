//! Tools about accounts: ours and others'.
use super::{
    Registrar, XTools, adds, read_only,
    run::{Access, already, done, now},
    scrape::SCRAPE_TIMEOUT,
    validate,
};
use crate::{
    scraper::{Moderation, ProfileUpdate, XScraper},
    types::XUser,
};
use anyhow::Result;
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct AccountParams {
    username: Option<String>,
}

#[derive(Deserialize)]
struct UsersParams {
    username: Option<String>,
    limit: f64,
}

#[derive(Deserialize)]
struct ProfileParams {
    name: Option<String>,
    bio: Option<String>,
    location: Option<String>,
    website: Option<String>,
    avatar_path: Option<String>,
    banner_path: Option<String>,
}

#[derive(Deserialize)]
struct UserParams {
    username: String,
}

#[derive(Clone, Copy)]
enum Relation {
    Following,
    Followers,
}

pub fn register(registrar: Registrar) -> Registrar {
    let who = || {
        describe(
            "Nom d'utilisateur (sans @, pas d'URL) ; le compte connecté si absent",
            zod::string(),
        )
    };
    let users = || {
        zod::object().opt("username", who()).opt(
            "limit",
            describe(
                "Nombre maximum de comptes, ramené entre 1 et 100",
                zod::number(),
            )
            .default(20),
        )
    };
    let one = || {
        zod::object().field(
            "username",
            describe("Nom d'utilisateur (sans @)", zod::string()),
        )
    };
    let text = |description| describe(description, zod::string());
    registrar
        .tool(
            "get_x_account_info",
            read_only("Fiche d'un compte"),
            "Fiche d'un compte X (le vôtre par défaut) : nom, bio, localisation, site, abonnés, \
             abonnements, nombre de posts et relation avec vous (followed_by_me, follows_me, \
             muted, blocked). Un champ à null est inconnu, pas faux ni nul.",
            zod::object().opt("username", who()),
            XTools::get_x_account_info,
        )
        .tool(
            "list_x_following",
            read_only("Abonnements"),
            "Comptes suivis par un compte X (le vôtre par défaut). La liste peut être partielle : \
             l'absence d'un compte ne prouve pas qu'il n'est pas suivi (voir get_x_account_info).",
            users(),
            XTools::list_x_following,
        )
        .tool(
            "list_x_followers",
            read_only("Abonnés"),
            "Abonnés d'un compte X (le vôtre par défaut). La liste peut être partielle : \
             l'absence d'un compte ne prouve pas qu'il n'est pas abonné.",
            users(),
            XTools::list_x_followers,
        )
        .tool(
            "update_x_profile",
            adds("Modifier mon profil", true),
            "Modifie votre profil public, photo et bannière comprises. Donnez au moins un champ ; \
             seuls les champs donnés changent, et une chaîne vide efface la bio, la localisation ou le site. En cas \
             d'erreur renvoyée par X, elle est signalée.",
            zod::object()
                .opt("name", text("Nom affiché, 50 caractères au maximum"))
                .opt("bio", text("Bio, 160 caractères au maximum"))
                .opt("location", text("Localisation, 30 caractères au maximum"))
                .opt("website", text("Site web, 100 caractères au maximum"))
                .opt(
                    "avatar_path",
                    text("Photo de profil : chemin absolu d'un PNG, JPEG ou WebP, recadré au centre en carré"),
                )
                .opt(
                    "banner_path",
                    text("Bannière : chemin absolu d'un PNG, JPEG ou WebP, recadré au centre en 3:1"),
                ),
            XTools::update_x_profile,
        )
        .tool(
            "mute_x_user",
            adds("Mettre en sourdine", true),
            "Met un compte en sourdine : ses posts disparaissent de vos fils, sans qu'il en soit \
             averti.",
            one(),
            XTools::mute_x_user,
        )
        .tool(
            "unmute_x_user",
            adds("Retirer la sourdine", true),
            "Retire la sourdine d'un compte mis en sourdine avec mute_x_user ou depuis X.",
            one(),
            XTools::unmute_x_user,
        )
        .tool(
            "block_x_user",
            adds("Bloquer un compte", true).destructive(true),
            "Bloque un compte. Les abonnements entre vous sont rompus et ne reviennent pas au \
             déblocage.",
            one(),
            XTools::block_x_user,
        )
        .tool(
            "unblock_x_user",
            adds("Débloquer un compte", true),
            "Débloque un compte. Ne rétablit pas les abonnements rompus par le blocage.",
            one(),
            XTools::unblock_x_user,
        )
}

impl XTools {
    async fn get_x_account_info(&self, p: AccountParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let username = optional(&p.username)?;
            let read = async |x: &XScraper| x.account_info(username).await;
            let user = self.on_x(Access::Read, SCRAPE_TIMEOUT, ct, read).await?;
            Ok(json!(user))
        };
        self.respond("get_x_account_info", result.await)
    }

    async fn list_x_following(&self, p: UsersParams, ct: &CancellationToken) -> CallToolResult {
        let users = self.users(p, Relation::Following, ct).await;
        self.respond("list_x_following", users.map(|u| listing(&u)))
    }

    async fn list_x_followers(&self, p: UsersParams, ct: &CancellationToken) -> CallToolResult {
        let users = self.users(p, Relation::Followers, ct).await;
        self.respond("list_x_followers", users.map(|u| listing(&u)))
    }

    async fn users(
        &self,
        p: UsersParams,
        relation: Relation,
        ct: &CancellationToken,
    ) -> Result<Vec<XUser>> {
        let username = optional(&p.username)?;
        let limit = validate::limit(p.limit);
        let read = async |x: &XScraper| match relation {
            Relation::Following => x.following(username, limit).await,
            Relation::Followers => x.followers(username, limit).await,
        };
        self.on_x(Access::Read, SCRAPE_TIMEOUT, ct, read).await
    }

    async fn update_x_profile(&self, p: ProfileParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            validate::profile_fields(
                p.name.as_deref(),
                p.bio.as_deref(),
                p.location.as_deref(),
                p.website.as_deref(),
                p.avatar_path.as_deref(),
                p.banner_path.as_deref(),
            )?;
            let update = ProfileUpdate {
                name: p.name.as_deref(),
                bio: p.bio.as_deref(),
                location: p.location.as_deref(),
                website: p.website.as_deref(),
                avatar: p.avatar_path.as_deref().map(Path::new),
                banner: p.banner_path.as_deref().map(Path::new),
            };
            self.write(ct, async |x| x.update_profile(update).await)
                .await?;
            Ok(json!({ "success": true, "action": "update_profile", "timestamp": now() }))
        };
        self.respond("update_x_profile", result.await)
    }

    async fn mute_x_user(&self, p: UserParams, ct: &CancellationToken) -> CallToolResult {
        self.moderation("mute_x_user", p, Moderation::Mute, ct)
            .await
    }

    async fn unmute_x_user(&self, p: UserParams, ct: &CancellationToken) -> CallToolResult {
        self.moderation("unmute_x_user", p, Moderation::Unmute, ct)
            .await
    }

    async fn block_x_user(&self, p: UserParams, ct: &CancellationToken) -> CallToolResult {
        self.moderation("block_x_user", p, Moderation::Block, ct)
            .await
    }

    async fn unblock_x_user(&self, p: UserParams, ct: &CancellationToken) -> CallToolResult {
        self.moderation("unblock_x_user", p, Moderation::Unblock, ct)
            .await
    }

    async fn moderation(
        &self,
        tool: &str,
        p: UserParams,
        action: Moderation,
        ct: &CancellationToken,
    ) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            let act = async |x: &XScraper| -> Result<bool> {
                x.moderate(username, action).await?;
                Ok(x.was_unchanged())
            };
            let unchanged = self.write(ct, act).await?;
            let value = done(tool.trim_end_matches("_x_user"), "username", username);
            Ok(already(value, unchanged))
        };
        self.respond(tool, result.await)
    }
}

fn optional(username: &Option<String>) -> Result<Option<&str>> {
    username.as_deref().map(validate::username).transpose()
}

pub fn listing(users: &[XUser]) -> serde_json::Value {
    json!({ "users": users, "count": users.len() })
}
