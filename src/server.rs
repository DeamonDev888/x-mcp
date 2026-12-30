//! HTTP transport: litemcp servers on blocking threads, stopped from the tokio runtime.
use crate::{
    config::HttpConfig,
    tools::{self, STATUS_URI, XTools},
};
use anyhow::{Context, Result, anyhow, bail};
use litemcp::{
    ServerBuilder,
    auth::bearer::{BearerToken, BearerVerifier},
    http::BoundServer,
};
use std::{
    io::ErrorKind,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpStream, runtime::Handle, task::JoinSet, time::timeout};
use tokio_util::sync::CancellationToken;

/// The one right everything requires. litemcp refuses tools without a right once a token is set.
const RIGHT: &str = "x";
/// Longer than the longest call: litemcp closes older connections after their current response.
const CONNECTION_TTL: Duration = Duration::from_secs(60 * 60);
/// Time for litemcp to withdraw its announcement and drain connections (2 s each at most).
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The complete MCP server, not yet bound. Tools run on `runtime`.
pub fn build_server(state: Arc<XTools>, runtime: Handle) -> ServerBuilder {
    let builder = ServerBuilder::new("x-mcp-server", env!("CARGO_PKG_VERSION"))
        // Claude Code and FastMCP clients open with `initialize`, which the strict profile refuses.
        .legacy(true)
        // Each tool has its own deadline, longer than litemcp's 30 s default.
        .no_tool_timeout()
        .connection_ttl(CONNECTION_TTL)
        .on_call(|call| {
            let (name, duration) = (call.name.unwrap_or("-"), call.duration);
            tracing::info!(
                "{} {name} -> {:?} ({duration:.1?})",
                call.method,
                call.status
            );
        });
    let mut builder =
        tools::register_all(builder, state, runtime).require_resource_right(STATUS_URI, RIGHT);
    for tool in builder.tool_names() {
        builder = builder.require_right(&tool, RIGHT);
    }
    builder
}

/// Listens on every address the host resolves to: `localhost` is both 127.0.0.1 and ::1, and
/// clients differ in which one they try. `announce` lists the server in MCP Control.
/// Must be called from the tokio runtime that will run the tools.
pub async fn bind(
    http: &HttpConfig,
    state: &Arc<XTools>,
    announce: bool,
) -> Result<Vec<BoundServer>> {
    let HttpConfig {
        host,
        port,
        endpoint,
        bearer_token,
    } = http;
    let mut addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), *port))
        .await
        .with_context(|| format!("hôte invalide : {host}"))?
        .collect();
    addresses.sort_by_key(SocketAddr::is_ipv6);
    addresses.dedup();
    if bearer_token.is_none() && !addresses.iter().all(|address| address.ip().is_loopback()) {
        bail!(
            "FASTMCP_HOST={host} expose le serveur au réseau, or il agit avec un compte X \
             connecté : définissez MCP_BEARER_TOKEN, ou revenez à localhost"
        );
    }

    let mut builder = build_server(state.clone(), Handle::current()).route(endpoint);
    if host.parse::<IpAddr>().is_err() {
        builder = builder.allowed_hosts([host.as_str()]);
    }
    if let Some(token) = bearer_token {
        let token = BearerToken::new("mcp-client", token.as_str()).map_err(|_| {
            anyhow!("MCP_BEARER_TOKEN invalide : 24 caractères au moins, sans espace")
        })?;
        let verifier = BearerVerifier::new().with_token(token.with_right(RIGHT));
        builder = builder
            .verifier(Arc::new(verifier))
            .allow_preflight_header("Authorization");
    }

    let taken = || {
        anyhow!(
            "le port {port} est déjà utilisé sur {host}. Arrêtez l'autre programme ou changez \
             FASTMCP_PORT"
        )
    };
    let mut bound = Vec::new();
    let mut last_error = None;
    for address in addresses {
        // Windows lets a specific address share a port with a wildcard listener, so a successful
        // bind does not prove the port was free.
        if *port != 0
            && let Ok(Ok(_)) =
                timeout(Duration::from_millis(300), TcpStream::connect(address)).await
        {
            return Err(taken());
        }
        let mut builder = builder.clone();
        // One announcement per server name: the first address speaks for all.
        if announce && bound.is_empty() {
            builder = builder.announce().anti_zombie();
        }
        match builder.bind(&address.to_string()) {
            Ok(server) => bound.push(server),
            Err(error) if error.kind() == ErrorKind::AddrInUse => return Err(taken()),
            Err(error) if error.kind() == ErrorKind::InvalidInput => {
                return Err(error).with_context(|| format!("FASTMCP_ENDPOINT={endpoint}"));
            }
            Err(error) => last_error = Some(error),
        }
    }
    match (bound.is_empty(), last_error) {
        (true, Some(error)) => {
            Err(error).with_context(|| format!("impossible d'écouter sur {host}:{port}"))
        }
        (true, None) => bail!("{host} ne correspond à aucune adresse"),
        (false, _) => Ok(bound),
    }
}

/// Serves until `shutdown` is cancelled, then ends the calls in progress and closes the browser.
pub async fn serve(
    bound: Vec<BoundServer>,
    state: &XTools,
    shutdown: CancellationToken,
) -> Result<()> {
    let mut handles = Vec::new();
    let mut servers = JoinSet::new();
    for server in bound {
        let address = server.local_addr()?;
        tracing::info!("serveur MCP à l'écoute sur http://{address}");
        if !address.ip().is_loopback() {
            tracing::warn!(
                "ATTENTION : {address} est accessible depuis le réseau, en HTTP non chiffré. \
                 Quiconque obtient le jeton peut agir avec le compte X connecté."
            );
        }
        handles.push(server.handle());
        servers.spawn_blocking(move || server.serve());
    }
    let served = tokio::select! {
        Some(ended) = servers.join_next() => {
            ended.map_err(anyhow::Error::from).and_then(|result| Ok(result?))
        }
        () = shutdown.cancelled() => Ok(()),
    };
    for handle in handles {
        handle.shutdown();
    }
    state.close().await;
    let _ = timeout(STOP_TIMEOUT, async {
        while servers.join_next().await.is_some() {}
    })
    .await;
    served
}

/// Cancelled on Ctrl-C, or SIGTERM on unix.
pub fn shutdown_signal() -> CancellationToken {
    let token = CancellationToken::new();
    let signalled = token.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut terminate = signal(SignalKind::terminate()).expect("gestionnaire SIGTERM");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        signalled.cancel();
    });
    token
}
