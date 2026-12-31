//! Tools that manage the account's lists.
use super::{
    Registrar, XTools,
    account::listing,
    adds, read_only,
    run::{Access, failure, now, success},
    scrape::SCRAPE_TIMEOUT,
    validate,
};
use crate::{scraper::XScraper, types::BatchResult};
use anyhow::Result;
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Added to `WRITE_TIMEOUT` for each user of a bulk call.
const BULK_USER_TIMEOUT: Duration = Duration::from_secs(45);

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
    let list = || {
        describe(
            "ID numérique de la liste (préférable) ou son nom exact",
            zod::string(),
        )
    };
    registrar
        .tool(
            "list_user_lists",
            read_only("Mes listes"),
            "Énumère les listes X du compte avec leur ID numérique. À appeler avant toute autre \
             opération sur une liste, et à nouveau si une liste est introuvable : les ID ont pu \
             changer.",
            zod::object(),
            XTools::list_user_lists,
        )
        .tool(
            "create_x_list",
            adds("Créer une liste", false),
            "Crée une liste X et renvoie son ID numérique.",
            zod::object()
                .field("name", describe("Nom de la liste", zod::string()))
                .opt(
                    "description",
                    describe("Description de la liste", zod::string()),
                )
                .opt(
                    "private",
                    describe("Rend la liste privée", zod::boolean()).default(false),
                ),
            XTools::create_x_list,
        )
        .tool(
            "delete_x_list",
            adds("Supprimer une liste", true).destructive(true),
            "Supprime définitivement une liste X du compte. Vérifiez l'ID avec list_user_lists \
             avant l'appel.",
            zod::object().field(
                "list_id",
                describe("ID numérique de la liste à supprimer", zod::string()),
            ),
            XTools::delete_x_list,
        )
        .tool(
            "add_user_to_x_list",
            adds("Ajouter à une liste", true),
            "Ajoute un utilisateur à une liste X du compte. Préférez l'ID numérique au nom : des \
             noms peuvent être en double ou contenir des caractères invisibles. Appelez \
             list_user_lists d'abord pour connaître les ID.",
            zod::object()
                .field(
                    "username",
                    describe("Utilisateur à ajouter (sans @)", zod::string()),
                )
                .field("list_identifier", list()),
            XTools::add_user_to_x_list,
        )
        .tool(
            "list_x_list_members",
            read_only("Membres d'une liste"),
            "Comptes membres d'une liste X.",
            zod::object()
                .field(
                    "list_id",
                    describe("ID numérique de la liste", zod::string()),
                )
                .opt(
                    "limit",
                    describe("Nombre de comptes, 100 au maximum", zod::number()).default(20),
                ),
            XTools::list_x_list_members,
        )
        .tool(
            "remove_user_from_x_list",
            adds("Retirer d'une liste", true),
            "Retire un utilisateur d'une liste X du compte.",
            zod::object()
                .field(
                    "username",
                    describe("Utilisateur à retirer (sans @)", zod::string()),
                )
                .field("list_identifier", list()),
            XTools::remove_user_from_x_list,
        )
        .tool(
            "update_x_list",
            adds("Modifier une liste", true),
            "Change le nom, la description ou la confidentialité d'une de vos listes. Seuls les \
             champs donnés changent.",
            zod::object()
                .field(
                    "list_id",
                    describe("ID numérique de la liste", zod::string()),
                )
                .opt("name", describe("Nouveau nom", zod::string()))
                .opt(
                    "description",
                    describe("Nouvelle description", zod::string()),
                )
                .opt(
                    "private",
                    describe("Liste privée ou publique", zod::boolean()),
                ),
            XTools::update_x_list,
        )
        .tool(
            "bulk_add_users_to_x_list",
            adds("Ajouter plusieurs comptes à une liste", true),
            "Ajoute plusieurs utilisateurs à une liste X, 20 au maximum par appel (au-delà, X \
             bloque l'interface). Renvoie les comptes ajoutés (added) et ceux en échec (failed). \
             Préférez l'ID numérique de la liste, donné par list_user_lists. L'appel peut durer \
             plusieurs minutes.",
            zod::object()
                .field(
                    "usernames",
                    describe(
                        "Utilisateurs (sans @), 20 au maximum",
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
        let result = async {
            let username = validate::username(&p.username)?;
            let list = validate::text("list_identifier", &p.list_identifier)?;
            self.write(ct, async |x| x.add_user_to_list(username, list).await)
                .await?;
            Ok(json!({
                "success": true,
                "username": username,
                "list_identifier": list,
                "timestamp": now(),
            }))
        };
        self.respond("add_user_to_x_list", result.await)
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
        let result = async {
            let username = validate::username(&p.username)?;
            let list = validate::text("list_identifier", &p.list_identifier)?;
            self.write(ct, async |x| x.remove_user_from_list(username, list).await)
                .await?;
            Ok(json!({
                "success": true,
                "username": username,
                "list_identifier": list,
                "timestamp": now(),
            }))
        };
        self.respond("remove_user_from_x_list", result.await)
    }

    async fn update_x_list(&self, p: UpdateParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("list_id", &p.list_id)?;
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

    pub(super) async fn write<T>(
        &self,
        ct: &CancellationToken,
        op: impl AsyncFn(&XScraper) -> Result<T>,
    ) -> Result<T> {
        self.on_x(Access::Write, WRITE_TIMEOUT, ct, op).await
    }
}

pub fn done(action: &str, key: &str, target: &str) -> Value {
    json!({ "success": true, "action": action, key: target, "timestamp": now() })
}

fn bulk_result(BatchResult { added, failed }: &BatchResult) -> CallToolResult {
    let any_added = !added.is_empty();
    let value = json!({
        "success": any_added,
        "added": added,
        "failed": failed,
        "timestamp": now(),
    });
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
