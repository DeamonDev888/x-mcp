use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use std::{process::ExitCode, sync::Arc};
use x_mcp::{
    auth::{AuthState, AuthStatus, SessionCookies},
    config::Config,
    logger, server,
    tools::XTools,
};
use zeroize::Zeroizing;

/// Serveur MCP pour X (Twitter). Sans sous-commande, sert en HTTP sur http://localhost:3142/mcp.
#[derive(Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Vérifie la configuration sans contacter X, puis quitte (comme `status`)
    #[arg(long)]
    check: bool,
    /// Ne signale pas le serveur à MCP Control
    #[arg(long)]
    no_announce: bool,
    /// Port d'écoute ; prime sur FASTMCP_PORT (MCP Control le passe au lancement)
    #[arg(long)]
    port: Option<u16>,
}

#[derive(Subcommand)]
enum Command {
    /// Ouvre une fenêtre pour se connecter à X et attend la fin de la connexion
    Login,
    /// Supprime la session X enregistrée sur cette machine
    Logout,
    /// Affiche l'état de la configuration et de la session
    Status {
        /// Ouvre X pour vérifier réellement la session
        #[arg(long)]
        verify: bool,
    },
    /// Enregistre les cookies auth_token et ct0, demandés sur le terminal
    ImportCookies,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = tokio::runtime::Runtime::new().expect("démarrage du runtime tokio");
    let result = runtime.block_on(run(cli));
    // A blocking litemcp thread must not hold up the exit.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Erreur : {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let mut config = Config::from_env()?;
    if let Some(port) = cli.port {
        config.http.port = port;
    }
    let config = Arc::new(config);
    let command = match cli.command {
        Some(command) => command,
        None if cli.check => Command::Status { verify: false },
        None => return serve(config, !cli.no_announce).await,
    };
    let state = XTools::new(config.clone())?;
    let stop = server::shutdown_signal();
    let result = tokio::select! {
        result = execute(command, &config, &state) => result,
        () = stop.cancelled() => Err(anyhow::anyhow!("interrompu")),
    };
    state.close().await;
    result
}

async fn serve(config: Arc<Config>, announce: bool) -> Result<()> {
    let _log_guard = logger::init(&config)?;
    let state = XTools::new(config.clone())?;
    let bound = server::bind(&config.http, &state, announce).await?;
    if let Some(hint) = state.session().status().hint {
        tracing::warn!("{hint}");
    }
    let stop = server::shutdown_signal();
    let serving = async {
        let served = server::serve(bound, &state, stop.clone()).await;
        stop.cancel();
        served
    };
    // Joined rather than spawned: the watch's future cannot cross threads.
    let (served, ()) = tokio::join!(serving, state.clone().watch_mentions(stop.clone()));
    served
}

async fn execute(command: Command, config: &Config, state: &XTools) -> Result<()> {
    let session = state.session();
    match command {
        Command::Login => {
            eprintln!("Connectez-vous à X dans la fenêtre qui s'ouvre…");
            session.login().await?;
            print_session(&session.status());
        }
        Command::Logout => {
            session.logout()?;
            eprintln!("Session X supprimée de cette machine.");
            print_session(&session.status());
        }
        Command::Status { verify } => return status(config, state, verify).await,
        Command::ImportCookies => {
            eprintln!("Ces deux valeurs donnent accès au compte, comme un mot de passe.");
            let cookies = tokio::task::spawn_blocking(|| {
                anyhow::Ok(SessionCookies {
                    auth_token: secret("auth_token")?,
                    ct0: secret("ct0")?,
                })
            });
            session.import(cookies.await??)?;
            eprintln!("Session enregistrée. Pour la vérifier : x-mcp status --verify");
        }
    }
    Ok(())
}

/// Not echoed. Read from the terminal, never from arguments, which other programs can see.
fn secret(name: &str) -> Result<Zeroizing<String>> {
    let typed = rpassword::prompt_password(format!("{name} (saisie masquée) : "))
        .map(Zeroizing::new)
        .context("saisie impossible : lancez cette commande dans un terminal interactif")?;
    let value = typed.trim();
    ensure!(!value.is_empty(), "{name} est vide");
    Ok(Zeroizing::new(value.to_owned()))
}

async fn status(config: &Config, state: &XTools, verify: bool) -> Result<()> {
    let yes_no = |ok| if ok { "oui" } else { "NON" };
    let http = &config.http;
    let obscura_found = state.obscura_found();
    eprintln!("x-mcp {}", env!("CARGO_PKG_VERSION"));
    eprintln!(
        "Adresse         : http://{}:{}{}",
        http.host, http.port, http.endpoint
    );
    eprintln!("Jeton d'accès   : {}", yes_no(http.bearer_token.is_some()));
    let obscura = config.browser.obscura_path.display();
    eprintln!("Obscura présent : {} ({obscura})", yes_no(obscura_found));
    let health = state.status().await;
    eprintln!(
        "Base de données : {}",
        health["database"].as_str().unwrap_or_default()
    );
    let auth = if verify {
        state.verify(&Default::default()).await?
    } else {
        state.session().status()
    };
    print_session(&auth);
    if !obscura_found {
        bail!(
            "le binaire Obscura est introuvable : il est téléchargé au premier besoin, sauf si \
             OBSCURA_PATH désigne un fichier absent (voir README.md)"
        );
    }
    let usable = [AuthState::Active, AuthState::Unverified].contains(&auth.state);
    ensure!(usable, "la session X n'est pas utilisable");
    Ok(())
}

fn print_session(status: &AuthStatus) {
    let state = match status.state {
        AuthState::NotConfigured => "aucune",
        AuthState::Unverified => "enregistrée, pas encore vérifiée",
        AuthState::Active => "active",
        AuthState::Expired => "EXPIRÉE",
        AuthState::Locked => "VERROUILLÉE par X",
        AuthState::Suspended => "compte SUSPENDU",
        AuthState::RateLimited => "limitée temporairement par X",
    };
    eprintln!("Session X       : {state}");
    if let Some(handle) = &status.handle {
        eprintln!("Compte          : @{handle}");
    }
    if let Some(error) = &status.last_login_error {
        eprintln!("Dernier échec   : {error}");
    }
    if let Some(hint) = &status.hint {
        eprintln!("À faire         : {hint}");
    }
}
