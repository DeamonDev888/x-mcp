//! Session tools. None accepts a cookie or a password: arguments end up in chat transcripts.
use super::{
    Registrar, XTools, adds, read_only,
    run::{Access, success},
};
use crate::auth::{AuthError, AuthState, AuthStatus};
use anyhow::Result;
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const VERIFY_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Deserialize)]
struct StatusParams {
    verify: bool,
}

#[derive(Deserialize)]
struct NoParams {}

pub fn register(registrar: Registrar) -> Registrar {
    let verify = "Ouvre X pour vérifier réellement la session (10 à 20 s, 90 s au plus). \
                  Sinon, renvoie le dernier état connu.";
    registrar
        .tool(
            "x_auth_status",
            read_only("État de la session X"),
            "Indique si le compte X est connecté et, sinon, quoi faire (hint). Sans verify, \
             « unverified » veut dire que la session est enregistrée mais pas encore essayée. À \
             appeler après x_auth_login, ou quand un outil renvoie status \"auth_required\" ou \
             \"rate_limited\".",
            zod::object().opt("verify", describe(verify, zod::boolean()).default(false)),
            XTools::x_auth_status,
        )
        .tool(
            "x_auth_login",
            adds("Se connecter à X", true),
            "Ouvre une fenêtre de connexion à X sur la machine où tourne le serveur, et répond \
             aussitôt. L'utilisateur s'y connecte lui-même ; ne lui demandez jamais son mot de \
             passe ni ses cookies. Demandez-lui de le faire, puis appelez x_auth_status.",
            zod::object(),
            XTools::x_auth_login,
        )
        .tool(
            "x_auth_logout",
            adds("Oublier la session X", true)
                .destructive(true)
                .open_world(false),
            "Supprime la session X enregistrée par ce serveur. Les autres appareils du compte \
             restent connectés. Il faudra repasser par x_auth_login pour agir sur X.",
            zod::object(),
            XTools::x_auth_logout,
        )
}

impl XTools {
    async fn x_auth_status(&self, p: StatusParams, ct: &CancellationToken) -> CallToolResult {
        let status = if p.verify {
            self.verify(ct).await
        } else {
            Ok(self.session.status())
        };
        self.respond("x_auth_status", status.map(|status| json!(status)))
    }

    /// Asks X. A refused session is an answer, not an error.
    pub async fn verify(&self, ct: &CancellationToken) -> Result<AuthStatus> {
        let checked = self
            .on_x(Access::Read, VERIFY_TIMEOUT, ct, async |x| {
                match x.auth_state().await? {
                    (AuthState::Active, handle) => Ok(handle),
                    (state, _) => Err(AuthError::new(state).into()),
                }
            })
            .await;
        match checked {
            Ok(handle) => self.session.report(AuthState::Active, handle),
            Err(error) if error.is::<AuthError>() => {}
            Err(error) => return Err(error),
        }
        Ok(self.session.status())
    }

    async fn x_auth_login(&self, _: NoParams, _: &CancellationToken) -> CallToolResult {
        let already_open = self.session.status().login_in_progress;
        let started = if already_open {
            Ok(())
        } else {
            self.session.start_login()
        };
        let result = started.map(|()| {
            json!({
                "success": true,
                "status": if already_open { "login_already_open" } else { "login_started" },
                "message": "Une fenêtre de connexion à X est ouverte sur la machine où tourne le \
                            serveur. Demandez à l'utilisateur de s'y connecter, puis appelez \
                            x_auth_status.",
                "timeout_seconds": self.config.auth.login_timeout.as_secs(),
            })
        });
        self.respond("x_auth_login", result)
    }

    async fn x_auth_logout(&self, _: NoParams, _: &CancellationToken) -> CallToolResult {
        match self.session.logout() {
            Ok(()) => success(&json!({ "success": true, "auth": self.session.status() })),
            Err(error) => self.error("x_auth_logout", &error),
        }
    }
}
