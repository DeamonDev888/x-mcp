//! Server status, as a tool and as the `x://status` resource.
use super::{Registrar, XTools, adds, read_only, run::success};
use crate::auth::AuthState;
use anyhow::bail;
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct NoParams {}

#[derive(Deserialize)]
struct ControlParams {
    action: String,
}

const INSTALL_GUIDE: &str = "Obscura est téléchargé au premier besoin. Si cela échoue, vérifiez \
    l'accès à github.com, ou indiquez dans OBSCURA_PATH un binaire de \
    https://github.com/h4ckf0r0day/obscura/releases.";

pub fn register(registrar: Registrar) -> Registrar {
    let registrar = registrar.tool(
        "x_browser_control",
        adds("Contrôler le navigateur", false).open_world(false),
        "Démarre, arrête ou redémarre le navigateur Obscura. Il démarre seul au besoin : utilisez \
         « restart » quand des pages ne répondent plus. « stop » et « restart » interrompent les \
         appels en cours ; après une écriture interrompue, vérifiez sur X.",
        zod::object().field(
            "action",
            describe("« start », « stop » ou « restart »", zod::string()),
        ),
        XTools::x_browser_control,
    );
    registrar.tool(
        "x_scrape_status",
        read_only("État du serveur").open_world(false),
        "Indique l'état du serveur : version, base de données, session X, navigateur Obscura \
         installé, processus Obscura en cours (nombre, PID, mémoire, orphelins). Ne lance pas le navigateur et ne contacte pas X.",
        zod::object(),
        XTools::x_scrape_status,
    )
}

impl XTools {
    async fn x_scrape_status(&self, _: NoParams, _: &CancellationToken) -> CallToolResult {
        success(&self.status().await)
    }

    async fn x_browser_control(&self, p: ControlParams, _: &CancellationToken) -> CallToolResult {
        let result = async {
            let action = p.action.as_str();
            if !["start", "stop", "restart"].contains(&action) {
                bail!("action inconnue : {action:?} (start, stop ou restart)");
            }
            if action != "start" {
                self.browser.close().await;
            }
            if action != "stop" {
                self.browser.start().await?;
            }
            Ok(json!({ "success": true, "action": action, "browser": self.browser.status().await }))
        };
        self.respond("x_browser_control", result.await)
    }

    /// What can be told without starting the browser. Contains no secret.
    pub async fn status(&self) -> Value {
        let auth = self.session.status();
        // The database is optional: its absence is a state, not a startup error.
        let db = self.ready_db().await.map(|_| ());
        let connected = db.is_ok();
        let database = match db {
            Ok(()) => "connectée".to_owned(),
            Err(_) if self.config.db.is_none() => "désactivée (facultative)".to_owned(),
            Err(error) => format!("facultative, injoignable : {error:#}"),
        };
        json!({
            "status": "online",
            "server": "X MCP Server",
            "db_connected": connected,
            "database": database,
            "version": env!("CARGO_PKG_VERSION"),
            "session_configured": auth.state != AuthState::NotConfigured,
            "auth": auth,
            "obscura_found": self.obscura_found(),
            "obscura_install": (!self.obscura_found()).then_some(INSTALL_GUIDE),
            "browser": self.browser.status().await,
            "tools_loaded": [
                "ScraperTools", "ListManagementTools", "PostTools", "InteractionTools", "AuthTools",
            ],
        })
    }

    pub fn obscura_found(&self) -> bool {
        executable_exists(&self.config.browser.obscura_path)
    }
}

/// A bare name is looked up in PATH, as the process launcher does.
fn executable_exists(path: &Path) -> bool {
    if path.components().count() > 1 {
        return path.is_file();
    }
    let name = path.with_extension(std::env::consts::EXE_EXTENSION);
    std::env::var_os("PATH")
        .is_some_and(|dirs| std::env::split_paths(&dirs).any(|dir| dir.join(&name).is_file()))
}
