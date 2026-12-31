//! Tools that manage the account's lists.
use super::{
    Registrar, XTools,
    account::listing,
    adds, read_only,
    run::{Access, WRITE_TIMEOUT, already, done, failure, now, success},
    scrape::SCRAPE_TIMEOUT,
    validate,
};
use crate::{scraper::XScraper, types::BatchResult};
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Added to `WRITE_TIMEOUT` for each user of a bulk call.
const BULK_USER_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Deserialize)]
struct NoParams {}

#[derive(Deserialize)]
struct CreateParams {
    name: String,
    description: Option<String>,
    private: bool,
}

#[derive(Deserialize)]
struct DeleteParams {
    list_id: String,
}

#[derive(Deserialize)]
struct AddParams {
    username: String,
    list_identifier: String,
}

#[derive(Deserialize)]
struct MembersParams {
    list_id: String,
    limit: f64,
}

#[derive(Deserialize)]
struct UpdateParams {
    list_id: String,
    name: Option<String>,
    description: Option<String>,
    private: Option<bool>,
}

#[derive(Deserialize)]
struct BulkAddParams {
    usernames: Vec<String>,
    list_identifier: String,
}

pub fn register(registrar: Registrar) -> Registrar {
    let text = |description| describe(description, zod::string());
    let list =
        || text("ID numérique de la liste (préférable, voir list_user_lists) ou son nom exact");
    let list_id = || text("ID numérique de la liste, donné par list_user_lists");
    registrar
        .tool(
            "list_user_lists",
            read_only("Mes listes"),
            "Énumère les listes du compte : id, name, url, member_count (null si inconnu) et \
             mode. À appeler avant toute autre opération sur une liste, et à nouveau si une \
             liste est introuvable.",
            zod::object(),
            XTools::list_user_lists,
        )
        .tool(
            "create_x_list",
            adds("Créer une liste", false),
            "Crée une liste X et renvoie son ID numérique. La liste est publique sauf avec \
             private: true.",
            zod::object()
                .field("name", text("Nom de la liste, 1 à 25 caractères"))
                .opt(
                    "description",
                    text("Description, 100 caractères au maximum"),
                )
                .opt(
                    "private",
                    describe("Crée la liste privée", zod::boolean()).default(false),
                ),
            XTools::create_x_list,
        )
        .tool(
            "delete_x_list",
            adds("Supprimer une liste", true).destructive(true),
            "Supprime définitivement une liste du compte. Irréversible : vérifiez l'ID et le nom \
             avec list_user_lists avant l'appel.",
            zod::object().field("list_id", list_id()),
            XTools::delete_x_list,
        )
        .tool(
            "add_user_to_x_list",
            adds("Ajouter à une liste", true),
            "Ajoute un compte à une de vos listes. Préférez l'ID numérique au nom : deux listes \
             peuvent porter le même nom.",
            zod::object()
                .field("username", text("Compte à ajouter (sans @, pas d'URL)"))
                .field("list_identifier", list()),
            XTools::add_user_to_x_list,
        )
        .tool(
            "list_x_list_members",
            read_only("Membres d'une liste"),
            "Comptes membres d'une liste X. La liste renvoyée peut être partielle.",
            zod::object().field("list_id", list_id()).opt(
                "limit",
                describe(
                    "Nombre maximum de comptes, ramené entre 1 et 100",
                    zod::number(),
                )
                .default(20),
            ),
            XTools::list_x_list_members,
        )
        .tool(
            "remove_user_from_x_list",
            adds("Retirer d'une liste", true),
            "Retire un compte d'une de vos listes.",
            zod::object()
                .field("username", text("Compte à retirer (sans @, pas d'URL)"))
                .field("list_identifier", list()),
            XTools::remove_user_from_x_list,
        )
        .tool(
            "update_x_list",
            adds("Modifier une liste", true),
            "Change le nom, la description ou la confidentialité d'une de vos listes. Donnez au \
             moins un champ ; seuls les champs donnés changent.",
            zod::object()
                .field("list_id", list_id())
                .opt("name", text("Nouveau nom, 1 à 25 caractères"))
                .opt(
                    "description",
                    text("Nouvelle description, 100 caractères au maximum ; vide pour l'effacer"),
                )
                .opt(
                    "private",
                    describe("true : privée ; false : publique", zod::boolean()),
                ),
            XTools::update_x_list,
        )
        .tool(
            "bulk_add_users_to_x_list",
            adds("Ajouter plusieurs comptes à une liste", true),
            "Ajoute plusieurs comptes à une de vos listes, 20 au maximum par appel, les doublons \
             étant ignorés. Renvoie les comptes ajoutés (added) et en échec (failed) : success \
             signifie qu'au moins un a été ajouté, vérifiez toujours failed. L'appel peut durer \
             plusieurs minutes.",
            zod::object()
                .field(
                    "usernames",
                    describe(
                        "Noms d'utilisateur (sans @), 1 à 20",
                        zod::array(zod::string()),
                    ),
                )
                .field("list_identifier", list()),
            XTools::bulk_add_users_to_x_list,
        )
}

impl XTools {
    async fn list_user_lists(&self, _: NoParams, ct: &CancellationToken) -> CallToolResult {
        let lists = self.on_x(Access::Read, SCRAPE_TIMEOUT, ct, async |x| {
            x.user_lists().await
        });
        self.respond("list_user_lists", lists.await.map(|lists| json!(lists)))
    }

    async fn create_x_list(&self, p: CreateParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let name = validate::text("name", &p.name)?;
            let description = p.description.as_deref().unwrap_or_default();
            validate::list_fields(Some(name), Some(description))?;
            let create = async |x: &XScraper| x.create_list(name, description, p.private).await;
            let id = self.write(ct, create).await?;
            Ok(json!({ "success": true, "list_id": id, "name": name, "timestamp": now() }))
        };
        self.respond("create_x_list", result.await)
    }

    async fn delete_x_list(&self, p: DeleteParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("list_id", &p.list_id)?;
            self.write(ct, async |x| x.delete_list(id).await).await?;
            Ok(done("delete_list", "list_id", id))
        };
        self.respond("delete_x_list", result.await)
    }

    async fn add_user_to_x_list(&self, p: AddParams, ct: &CancellationToken) -> CallToolResult {
        self.membership("add_user_to_x_list", p, true, ct).await
    }

    async fn membership(
        &self,
        tool: &str,
        p: AddParams,
        member: bool,
        ct: &CancellationToken,
    ) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            let list = validate::text("list_identifier", &p.list_identifier)?;
            let change = async |x: &XScraper| {
                if member {
                    x.add_user_to_list(username, list).await?;
                } else {
                    x.remove_user_from_list(username, list).await?;
                }
                Ok(x.was_unchanged())
            };
            let unchanged = self.write(ct, change).await?;
            let action = if member {
                "add_to_list"
            } else {
                "remove_from_list"
            };
            let mut value = done(action, "username", username);
            value["list_identifier"] = list.into();
            Ok(already(value, unchanged))
        };
        self.respond(tool, result.await)
    }

    async fn list_x_list_members(
        &self,
        p: MembersParams,
        ct: &CancellationToken,
    ) -> CallToolResult {
        let result = async {
            let id = validate::id("list_id", &p.list_id)?;
            let limit = validate::limit(p.limit);
            let read = async |x: &XScraper| x.list_members(id, limit).await;
            let users = self.on_x(Access::Read, SCRAPE_TIMEOUT, ct, read).await?;
            Ok(listing(&users))
        };
        self.respond("list_x_list_members", result.await)
    }

    async fn remove_user_from_x_list(
        &self,
        p: AddParams,
        ct: &CancellationToken,
    ) -> CallToolResult {
        self.membership("remove_user_from_x_list", p, false, ct)
            .await
    }

    async fn update_x_list(&self, p: UpdateParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("list_id", &p.list_id)?;
            validate::changes(&[
                p.name.is_some(),
                p.description.is_some(),
                p.private.is_some(),
            ])?;
            validate::list_fields(p.name.as_deref(), p.description.as_deref())?;
            let update = async |x: &XScraper| {
                x.update_list(id, p.name.as_deref(), p.description.as_deref(), p.private)
                    .await
            };
            self.write(ct, update).await?;
            Ok(done("update_list", "list_id", id))
        };
        self.respond("update_x_list", result.await)
    }

    async fn bulk_add_users_to_x_list(
        &self,
        p: BulkAddParams,
        ct: &CancellationToken,
    ) -> CallToolResult {
        let result = async {
            let usernames = validate::usernames(&p.usernames)?;
            let list = validate::text("list_identifier", &p.list_identifier)?;
            let limit = WRITE_TIMEOUT + BULK_USER_TIMEOUT * usernames.len() as u32;
            let add = async |x: &XScraper| x.bulk_add_users(&usernames, list).await;
            self.on_x(Access::Write, limit, ct, add).await
        };
        match result.await {
            Ok(batch) => bulk_result(&batch),
            Err(error) => self.error("bulk_add_users_to_x_list", &error),
        }
    }
}

fn bulk_result(BatchResult { added, failed }: &BatchResult) -> CallToolResult {
    let any_added = !added.is_empty();
    let mut value = json!({
        "success": any_added,
        "added": added,
        "failed": failed,
        "timestamp": now(),
    });
    if !any_added {
        value["error"] = "aucun compte ajouté".into();
    }
    if !failed.is_empty() {
        value["hint"] = "Un échec peut avoir abouti (délai dépassé) : vérifiez avec \
                         list_x_list_members. Pour connaître la cause, réessayez un seul compte \
                         avec add_user_to_x_list, sans insister si X limite les requêtes."
            .into();
    }
    if any_added {
        success(&value)
    } else {
        failure(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bulk_call_that_adds_nobody_is_an_error() {
        let batch = |added: &[&str]| BatchResult {
            added: added.iter().map(|s| s.to_string()).collect(),
            failed: vec!["b".into()],
        };
        assert_eq!(bulk_result(&batch(&["a"])).is_error, None);
        assert_eq!(bulk_result(&batch(&[])).is_error, Some(true));
    }
}
