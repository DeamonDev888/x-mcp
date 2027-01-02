//! MCP tools: shared state and registration. One module per domain.
mod account;
mod auth;
mod dms;
mod interactions;
mod lists;
mod posts;
mod run;
mod scrape;
mod status;
mod validate;
mod watch;

use crate::{auth::SessionManager, browser::Browser, config::Config, db::Db, enhancer::Enhancer};
use anyhow::{Context, Result};
use litemcp::{
    ServerBuilder,
    protocol::{CallToolResult, ResourceContents, ToolAnnotations},
    zod::Obj,
};
use serde::de::DeserializeOwned;
use std::{sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::{Mutex, RwLock},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

pub const EXPECTED_TOOL_COUNT: usize = 45;
pub const STATUS_URI: &str = "x://status";

/// An unreachable database must not hold up a call.
const DB_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a shutdown waits for calls to close their page.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(20);

/// State shared by all tools.
pub struct XTools {
    config: Arc<Config>,
    session: Arc<SessionManager>,
    browser: Browser,
    db: Option<Db>,
    enhancer: Enhancer,
    /// Held for the length of a write: all writes act on the same X account.
    writes: Mutex<()>,
    /// Read-locked by each call in progress, so that `close` can wait for them.
    calls: RwLock<()>,
    shutdown: CancellationToken,
}

impl XTools {
    pub fn new(config: Arc<Config>) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            session: SessionManager::new(config.auth.clone()),
            browser: Browser::new(config.browser.clone()),
            db: config.db.as_ref().map(Db::new).transpose()?,
            enhancer: Enhancer::new(config.translate),
            writes: Mutex::default(),
            calls: RwLock::default(),
            shutdown: CancellationToken::new(),
            config,
        }))
    }

    pub fn session(&self) -> &Arc<SessionManager> {
        &self.session
    }

    /// Cancels the calls in progress, waits for them to clean up, then stops the browser.
    /// Also closes the sign-in window.
    pub async fn close(&self) {
        self.shutdown.cancel();
        self.session.shutdown().await;
        if timeout(SHUTDOWN_GRACE, self.calls.write()).await.is_err() {
            tracing::warn!("des appels sont encore en cours : arrêt forcé");
        }
        self.browser.close().await;
    }

    async fn ready_db(&self) -> Result<&Db> {
        let db = self
            .db
            .as_ref()
            .context("base de données désactivée (DB_ENABLED=false)")?;
        timeout(DB_TIMEOUT, db.ensure_ready())
            .await
            .context("la base de données ne répond pas")??;
        Ok(db)
    }
}

/// Declares every tool and the status resource on `builder`; their async work runs on `runtime`.
pub fn register_all(builder: ServerBuilder, state: Arc<XTools>, runtime: Handle) -> ServerBuilder {
    let (status_state, status_runtime) = (state.clone(), runtime.clone());
    let builder = builder
        .resource(
            STATUS_URI,
            "x-status",
            "État du serveur, de la session X et de la base de données",
            move || {
                let status = status_runtime.block_on(status_state.status());
                Ok(ResourceContents {
                    uri: STATUS_URI.into(),
                    mime_type: Some("application/json".into()),
                    text: format!("{status:#}"),
                })
            },
        )
        .resource_mime_type(STATUS_URI, "application/json");
    let mut registrar = Registrar {
        builder,
        state: state.clone(),
        runtime,
        denied: Vec::new(),
    };
    for register in [
        status::register,
        auth::register,
        scrape::register,
        lists::register,
        account::register,
        posts::register,
        interactions::register,
        dms::register,
    ] {
        registrar = register(registrar);
    }
    if !state.config.deny_tools.is_empty() {
        let unknown: Vec<&str> = state
            .config
            .deny_tools
            .iter()
            .filter(|name| !registrar.denied.contains(&name.as_str()))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            tracing::warn!(
                "X_DENY_TOOLS contient des noms d'outils inconnus : {}",
                unknown.join(", ")
            );
        }
        if !registrar.denied.is_empty() {
            tracing::info!(
                "outils désactivés (X_DENY_TOOLS) : {}",
                registrar.denied.join(", ")
            );
        }
    }
    registrar.builder
}

/// Adds async tools to a synchronous litemcp server.
struct Registrar {
    builder: ServerBuilder,
    state: Arc<XTools>,
    runtime: Handle,
    denied: Vec<&'static str>,
}

impl Registrar {
    fn tool<P: DeserializeOwned>(
        mut self,
        name: &'static str,
        annotations: ToolAnnotations,
        description: &str,
        schema: Obj,
        call: impl AsyncFn(&XTools, P, &CancellationToken) -> CallToolResult + Send + Sync + 'static,
    ) -> Self {
        if self.state.config.deny_tools.contains(name) {
            self.denied.push(name);
            return self;
        }
        let (state, runtime) = (self.state.clone(), self.runtime.clone());
        let handler = move |params: P| {
            Ok(runtime.block_on(state.run(async |ct| call(&state, params, ct).await)))
        };
        self.builder = self
            .builder
            .tool_result_parse(name, description, schema.strict(), handler)
            .annotate(name, annotations);
        self
    }
}

fn read_only(title: &str) -> ToolAnnotations {
    ToolAnnotations::new()
        .title(title)
        .read_only(true)
        .open_world(true)
}

/// A change that removes nothing. `idempotent`: repeating it changes nothing more.
fn adds(title: &str, idempotent: bool) -> ToolAnnotations {
    ToolAnnotations::new()
        .title(title)
        .read_only(false)
        .destructive(false)
        .idempotent(idempotent)
        .open_world(true)
}

#[cfg(test)]
fn test_state(vars: &[(&str, &str)]) -> Arc<XTools> {
    let root = std::env::temp_dir().join(format!("x-mcp-tools-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&root).unwrap();
    let mut vars: std::collections::HashMap<_, _> = vars
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    vars.insert("X_AUTO_LOGIN".into(), "false".into());
    XTools::new(Arc::new(Config::from_vars(&vars, &root).unwrap())).unwrap()
}
