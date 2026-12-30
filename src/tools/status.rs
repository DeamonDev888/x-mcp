//! Server status, as a tool and as the `x://status` resource.
use super::{Registrar, XTools, read_only, run::success};
use crate::auth::AuthState;
use litemcp::{protocol::CallToolResult, zod};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct NoParams {}

pub fn register(registrar: Registrar) -> Registrar {
    registrar.tool(
        "x_scrape_status",
        read_only("État du serveur").open_world(false),
        "Indique l'état du serveur : version, base de données, session X, navigateur Obscura \
         installé. Ne lance pas le navigateur et ne contacte pas X.",
        zod::object(),
        XTools::x_scrape_status,
    )
}

impl XTools {
    async fn x_scrape_status(&self, _: NoParams, _: &CancellationToken) -> CallToolResult {
        success(&self.status().await)
    }

    /// What can be told without starting the browser. Contains no secret.
    pub async fn status(&self) -> Value {
        let auth = self.session.status();
        let db_error = self
            .ready_db()
            .await
            .err()
            .map(|error| format!("{error:#}"));
        json!({
            "status": "online",
            "server": "X MCP Server",
            "db_connected": db_error.is_none(),
            "init_error": db_error,
            "version": env!("CARGO_PKG_VERSION"),
            "session_configured": auth.state != AuthState::NotConfigured,
            "auth": auth,
            "obscura_found": self.obscura_found(),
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
