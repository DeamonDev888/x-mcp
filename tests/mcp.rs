//! End-to-end tests of the MCP server over real HTTP. Nothing here contacts X, starts a browser,
//! reads the user's `.env`, or announces a server to MCP Control.
use litemcp::client::{Client, ClientError};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{runtime::Runtime, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use x_mcp::{
    config::Config,
    server,
    tools::{EXPECTED_TOOL_COUNT, STATUS_URI, XTools},
};

const AUTH_TOKEN: &str = "0123456789secretauthtoken0123456789abcdef";
const CT0: &str = "fedcba9876secretct0fedcba9876";
const BEARER: &str = "un-jeton-de-test-assez-long";

/// An empty directory of its own, so that no real `.env` or session is found.
fn temp_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!("x-mcp-test-{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn config(vars: &[(&str, &str)]) -> Config {
    let mut all: HashMap<String, String> = [
        ("FASTMCP_HOST", "127.0.0.1"),
        ("FASTMCP_PORT", "0"),
        ("X_AUTO_LOGIN", "false"),
        // Any attempt to start a browser fails here instead of reaching X.
        ("OBSCURA_PATH", "absent/obscura.exe"),
    ]
    .into_iter()
    .chain(vars.iter().copied())
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    all.retain(|_, value| !value.is_empty());
    Config::from_vars(&all, &temp_root()).unwrap()
}

struct TestServer {
    runtime: Runtime,
    addresses: Vec<SocketAddr>,
    stop: CancellationToken,
    serving: Option<JoinHandle<anyhow::Result<()>>>,
}

impl TestServer {
    fn start(vars: &[(&str, &str)]) -> Self {
        let runtime = Runtime::new().unwrap();
        let config = Arc::new(config(vars));
        let state = XTools::new(config.clone()).unwrap();
        let bound = runtime
            .block_on(server::bind(&config.http, &state, false))
            .unwrap();
        let addresses = bound
            .iter()
            .map(|server| server.local_addr().unwrap())
            .collect();
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let serving = runtime.spawn(async move { server::serve(bound, &state, stopped).await });
        Self {
            runtime,
            addresses,
            stop,
            serving: Some(serving),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/mcp", self.addresses[0])
    }

    fn client(&self) -> Client {
        Client::new(self.url())
    }

    /// A raw request, as sent by clients of the 2025 protocol.
    fn post(&self, body: Value, headers: &[(&str, &str)]) -> (u16, Value) {
        self.runtime.block_on(async {
            let mut request = reqwest::Client::new()
                .post(self.url())
                .header("Accept", "application/json, text/event-stream")
                .json(&body);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            let text = response.text().await.unwrap();
            (
                status,
                serde_json::from_str(&text).unwrap_or(Value::String(text)),
            )
        })
    }

    fn call(&self, tool: &str, arguments: Value) -> (bool, Value) {
        let body = json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        });
        let (_, reply) = self.post(body, &[("MCP-Protocol-Version", "2025-11-25")]);
        let result = &reply["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"));
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
        assert!(result.get("structuredContent").is_none(), "{reply}");
        (
            result["isError"] == true,
            serde_json::from_str(text).unwrap(),
        )
    }

    fn stop(&mut self) {
        self.stop.cancel();
        if let Some(serving) = self.serving.take() {
            self.runtime.block_on(serving).unwrap().unwrap();
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(serving) = self.serving.take() {
            let _ = self.runtime.block_on(serving);
        }
    }
}

fn list_tools() -> Value {
    json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })
}

/// Name, then parameters as `name:type`, `name?:type` when optional, `name=default:type`.
fn signatures(tools: &Value) -> BTreeMap<String, Vec<String>> {
    let signature = |tool: &Value| {
        let schema = &tool["inputSchema"];
        assert_eq!(schema["additionalProperties"], false, "{tool}");
        let empty = json!([]);
        let required = schema
            .get("required")
            .unwrap_or(&empty)
            .as_array()
            .unwrap()
            .clone();
        let mut parameters: Vec<String> = schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, property)| {
                assert!(property["description"].is_string(), "{name} : {property}");
                let kind = match &property["type"] {
                    Value::Array(kinds) => kinds[0].as_str().unwrap(),
                    kind => kind.as_str().unwrap(),
                };
                match property.get("default") {
                    Some(default) => format!("{name}={default}:{kind}"),
                    None if required.contains(&json!(name)) => format!("{name}:{kind}"),
                    None => format!("{name}?:{kind}"),
                }
            })
            .collect();
        parameters.sort();
        parameters
    };
    tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| (tool["name"].as_str().unwrap().to_string(), signature(tool)))
        .collect()
}

#[test]
fn legacy_clients_can_initialize_list_and_call() {
    let server = TestServer::start(&[]);
    let (status, reply) = server.post(
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            },
        }),
        &[],
    );
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["serverInfo"]["name"], "x-mcp-server");
    assert_eq!(
        reply["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    let version = [("MCP-Protocol-Version", "2025-11-25")];
    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert_eq!(server.post(initialized, &version).0, 202);
    let (_, reply) = server.post(list_tools(), &version);
    assert_eq!(
        reply["result"]["tools"].as_array().unwrap().len(),
        EXPECTED_TOOL_COUNT
    );
    let (is_error, status) = server.call("x_scrape_status", json!({}));
    assert!(!is_error);
    assert_eq!(status["status"], "online");
}

#[test]
fn the_catalogue_matches_the_typescript_server() {
    let server = TestServer::start(&[]);
    let tools = server.client().list_tools().unwrap();
    let scrape =
        |subject: &'static str| vec!["limit=10:number", subject, "save_to_db=false:boolean"];
    let mut expected = BTreeMap::from([
        ("scrape_x_search", scrape("query:string")),
        ("scrape_x_profile", scrape("username:string")),
        ("scrape_x_list", scrape("list_id:string")),
        ("scrape_x_tweet", scrape("tweet_id:string")),
        (
            "scrape_x_home",
            vec!["limit=10:number", "save_to_db=false:boolean"],
        ),
        (
            "scrape_x_notifications",
            vec![
                "limit=10:number",
                "mentions_only=true:boolean",
                "save_to_db=false:boolean",
                "tab?:string",
            ],
        ),
        (
            "list_x_bookmarks",
            vec!["limit=10:number", "save_to_db=false:boolean"],
        ),
        ("get_x_tweet_analytics", vec!["tweet_id:string"]),
        ("list_user_lists", vec![]),
        (
            "create_x_list",
            vec![
                "description?:string",
                "name:string",
                "private=false:boolean",
            ],
        ),
        ("delete_x_list", vec!["list_id:string"]),
        (
            "add_user_to_x_list",
            vec!["list_identifier:string", "username:string"],
        ),
        (
            "bulk_add_users_to_x_list",
            vec!["list_identifier:string", "usernames:array"],
        ),
        ("post_x_tweet", vec!["content:string", "media_path?:string"]),
        (
            "reply_to_x_tweet",
            vec!["content:string", "tweet_id:string"],
        ),
        ("quote_x_tweet", vec!["content:string", "tweet_id:string"]),
        ("delete_x_tweet", vec!["tweet_id:string"]),
        ("pin_x_tweet", vec!["tweet_id:string"]),
        ("unpin_x_tweet", vec!["tweet_id:string"]),
        ("like_x_tweet", vec!["tweet_id:string"]),
        ("unlike_x_tweet", vec!["tweet_id:string"]),
        ("retweet_x_tweet", vec!["tweet_id:string"]),
        ("unretweet_x_tweet", vec!["tweet_id:string"]),
        ("bookmark_x_tweet", vec!["tweet_id:string"]),
        ("unbookmark_x_tweet", vec!["tweet_id:string"]),
        ("list_x_dms", vec!["limit=20:number"]),
        ("send_x_dm", vec!["content:string", "username:string"]),
        ("follow_x_user", vec!["username:string"]),
        ("unfollow_x_user", vec!["username:string"]),
        ("x_scrape_status", vec![]),
        ("x_browser_control", vec!["action:string"]),
        // New in this version.
        ("x_auth_status", vec!["verify=false:boolean"]),
        ("x_auth_login", vec![]),
        ("x_auth_logout", vec![]),
        (
            "list_x_list_members",
            vec!["limit=20:number", "list_id:string"],
        ),
        (
            "remove_user_from_x_list",
            vec!["list_identifier:string", "username:string"],
        ),
        (
            "update_x_list",
            vec![
                "description?:string",
                "list_id:string",
                "name?:string",
                "private?:boolean",
            ],
        ),
        ("get_x_account_info", vec!["username?:string"]),
        (
            "list_x_following",
            vec!["limit=20:number", "username?:string"],
        ),
        (
            "list_x_followers",
            vec!["limit=20:number", "username?:string"],
        ),
        (
            "update_x_profile",
            vec![
                "avatar_path?:string",
                "banner_path?:string",
                "bio?:string",
                "location?:string",
                "name?:string",
                "website?:string",
            ],
        ),
        ("mute_x_user", vec!["username:string"]),
        ("unmute_x_user", vec!["username:string"]),
        ("block_x_user", vec!["username:string"]),
        ("unblock_x_user", vec!["username:string"]),
    ])
    .into_iter()
    .map(|(name, parameters)| {
        let mut parameters: Vec<_> = parameters.into_iter().map(String::from).collect();
        parameters.sort();
        (name.to_string(), parameters)
    })
    .collect::<BTreeMap<_, _>>();
    let actual = signatures(&tools);
    assert_eq!(actual.len(), EXPECTED_TOOL_COUNT);
    for (name, parameters) in actual {
        assert_eq!(expected.remove(&name), Some(parameters), "{name}");
    }
    assert!(expected.is_empty(), "{expected:?}");
}

#[test]
fn annotations_tell_reads_from_writes() {
    let server = TestServer::start(&[]);
    let tools = server.client().list_tools().unwrap();
    let with = |hint: &str| {
        let mut names: Vec<_> = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| tool["annotations"][hint] == true)
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        with("readOnlyHint"),
        [
            "get_x_account_info",
            "get_x_tweet_analytics",
            "list_user_lists",
            "list_x_bookmarks",
            "list_x_dms",
            "list_x_followers",
            "list_x_following",
            "list_x_list_members",
            "scrape_x_home",
            "scrape_x_list",
            "scrape_x_notifications",
            "scrape_x_profile",
            "scrape_x_search",
            "scrape_x_tweet",
            "x_auth_status",
            "x_scrape_status",
        ]
    );
    assert_eq!(
        with("destructiveHint"),
        [
            "block_x_user",
            "delete_x_list",
            "delete_x_tweet",
            "x_auth_logout"
        ]
    );
}

#[test]
fn schema_errors_are_refused_before_the_tool() {
    let server = TestServer::start(&[]);
    for (tool, arguments) in [
        ("scrape_x_search", json!({})),
        ("scrape_x_search", json!({ "query": "a", "limit": "dix" })),
        ("post_x_tweet", json!({ "content": "a", "inconnu": 1 })),
        (
            "bulk_add_users_to_x_list",
            json!({ "usernames": "a", "list_identifier": "1" }),
        ),
        // Secrets are not accepted as arguments.
        ("x_auth_login", json!({ "auth_token": "a", "ct0": "b" })),
        ("x_browser_control", json!({ "action": "kill" })),
    ] {
        let error = server
            .client()
            .call_tool(tool, arguments.clone())
            .unwrap_err();
        assert!(
            error.to_string().contains("-32602"),
            "{tool} {arguments} : {error}"
        );
    }
}

#[test]
fn invalid_values_are_tool_errors_with_a_cause() {
    let server = TestServer::start(&[]);
    let many: Vec<_> = (0..21).map(|n| format!("user{n}")).collect();
    for (tool, arguments, cause) in [
        ("scrape_x_search", json!({ "query": " " }), "query est vide"),
        (
            "scrape_x_profile",
            json!({ "username": "a/b" }),
            "nom d'utilisateur invalide",
        ),
        (
            "scrape_x_list",
            json!({ "list_id": "ma liste" }),
            "ID numérique",
        ),
        (
            "delete_x_list",
            json!({ "list_id": "ma liste" }),
            "ID numérique",
        ),
        ("create_x_list", json!({ "name": "" }), "name est vide"),
        (
            "post_x_tweet",
            json!({ "content": "é".repeat(281) }),
            "281 caractères",
        ),
        (
            "post_x_tweet",
            json!({ "content": "a", "media_path": "a.png" }),
            "chemin absolu",
        ),
        (
            "reply_to_x_tweet",
            json!({ "tweet_id": "x", "content": "a" }),
            "ID numérique",
        ),
        (
            "quote_x_tweet",
            json!({ "tweet_id": "1", "content": "" }),
            "content est vide",
        ),
        ("like_x_tweet", json!({ "tweet_id": "" }), "ID numérique"),
        (
            "follow_x_user",
            json!({ "username": "seize_caracteres" }),
            "nom d'utilisateur invalide",
        ),
        (
            "create_x_list",
            json!({ "name": "a".repeat(26) }),
            "25 caractères",
        ),
        (
            "update_x_list",
            json!({ "list_id": "1" }),
            "aucun champ à modifier",
        ),
        ("update_x_profile", json!({}), "aucun champ à modifier"),
        (
            "update_x_profile",
            json!({ "bio": "a".repeat(161) }),
            "160 caractères",
        ),
        (
            "bulk_add_users_to_x_list",
            json!({ "usernames": many, "list_identifier": "1" }),
            "maximum 20",
        ),
    ] {
        let (is_error, value) = server.call(tool, arguments);
        assert!(is_error, "{tool}");
        assert_eq!(value["status"], "error");
        assert_eq!(value["tool"], tool);
        assert!(value["error"].as_str().unwrap().contains(cause), "{value}");
    }
    let error = server
        .client()
        .call_tool("like_x_tweet", json!({ "tweet_id": "" }))
        .unwrap_err();
    assert!(matches!(error, ClientError::ToolError { .. }), "{error}");
}

#[test]
fn without_a_session_tools_ask_for_a_sign_in() {
    let server = TestServer::start(&[]);
    for (tool, arguments) in [
        ("scrape_x_search", json!({ "query": "$ES" })),
        ("scrape_x_list", json!({ "list_id": "1" })),
        ("scrape_x_home", json!({})),
        ("scrape_x_notifications", json!({})),
        ("list_user_lists", json!({})),
        ("create_x_list", json!({ "name": "a" })),
        ("delete_x_list", json!({ "list_id": "1" })),
        (
            "add_user_to_x_list",
            json!({ "username": "a", "list_identifier": "1" }),
        ),
        (
            "bulk_add_users_to_x_list",
            json!({ "usernames": ["a"], "list_identifier": "1" }),
        ),
        ("post_x_tweet", json!({ "content": "a" })),
        (
            "reply_to_x_tweet",
            json!({ "tweet_id": "1", "content": "a" }),
        ),
        ("quote_x_tweet", json!({ "tweet_id": "1", "content": "a" })),
        ("delete_x_tweet", json!({ "tweet_id": "1" })),
        ("like_x_tweet", json!({ "tweet_id": "1" })),
        ("unlike_x_tweet", json!({ "tweet_id": "1" })),
        ("retweet_x_tweet", json!({ "tweet_id": "1" })),
        ("unretweet_x_tweet", json!({ "tweet_id": "1" })),
        ("follow_x_user", json!({ "username": "a" })),
        ("unfollow_x_user", json!({ "username": "a" })),
        ("bookmark_x_tweet", json!({ "tweet_id": "1" })),
        ("unbookmark_x_tweet", json!({ "tweet_id": "1" })),
        ("list_x_bookmarks", json!({})),
        ("pin_x_tweet", json!({ "tweet_id": "1" })),
        ("unpin_x_tweet", json!({ "tweet_id": "1" })),
        ("get_x_tweet_analytics", json!({ "tweet_id": "1" })),
        ("list_x_dms", json!({})),
        ("send_x_dm", json!({ "username": "a", "content": "hi" })),
    ] {
        let (is_error, value) = server.call(tool, arguments);
        assert!(is_error, "{tool}");
        assert_eq!(value["status"], "auth_required", "{tool} : {value}");
        assert_eq!(value["auth_state"], "not_configured");
        assert!(
            value["hint"].as_str().unwrap().contains("x_auth_login"),
            "{value}"
        );
    }
    // Works signed out: it gets as far as the (absent) browser.
    let (is_error, value) = server.call("scrape_x_profile", json!({ "username": "a" }));
    assert!(is_error);
    assert_eq!(value["status"], "error", "{value}");
}

#[test]
fn deny_tools_hides_blocked_tools() {
    let denied = "x_auth_logout, delete_x_tweet, delete_x_list, block_x_user, update_x_profile";
    let server = TestServer::start(&[("X_DENY_TOOLS", denied)]);
    let tools = server.client().list_tools().unwrap();
    let names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), EXPECTED_TOOL_COUNT - 5);
    for blocked in [
        "x_auth_logout",
        "delete_x_tweet",
        "delete_x_list",
        "block_x_user",
        "update_x_profile",
    ] {
        assert!(
            !names.contains(&blocked),
            "{blocked} ne doit pas être exposé"
        );
        assert!(
            server.client().call_tool(blocked, json!({})).is_err(),
            "{blocked} doit être refusé"
        );
    }
    let (_, status) = server.call("x_scrape_status", json!({}));
    assert_eq!(
        status["denied_tools"],
        json!([
            "block_x_user",
            "delete_x_list",
            "delete_x_tweet",
            "update_x_profile",
            "x_auth_logout"
        ])
    );
}

#[test]
fn status_is_the_same_as_a_tool_and_as_a_resource() {
    let server = TestServer::start(&[]);
    let (_, tool) = server.call("x_scrape_status", json!({}));
    assert_eq!(tool["db_connected"], false);
    // No binary here: nothing is known of it, but stealth is asked for all the same.
    let diagnostic = &tool["diagnostic"];
    assert_eq!(diagnostic["obscura_version"], Value::Null);
    assert_eq!(
        diagnostic["stealth"],
        json!({ "requested": true, "build": "unknown" })
    );
    assert_eq!(diagnostic["missing_apis"], json!([]));
    assert_eq!(diagnostic["recent_js_errors"], json!([]));
    assert_eq!(tool["database"], "désactivée (facultative)");
    assert_eq!(tool["session_configured"], false);
    assert_eq!(tool["auth"]["state"], "not_configured");
    assert_eq!(tool["obscura_found"], false);
    let read = json!({
        "jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": { "uri": STATUS_URI },
    });
    let (_, reply) = server.post(read, &[("MCP-Protocol-Version", "2025-11-25")]);
    let contents = &reply["result"]["contents"][0];
    assert_eq!(contents["mimeType"], "application/json");
    let resource: Value = serde_json::from_str(contents["text"].as_str().unwrap()).unwrap();
    assert_eq!(resource, tool);
}

#[test]
fn no_secret_is_ever_shown() {
    let server = TestServer::start(&[
        ("X_AUTH_TOKEN", AUTH_TOKEN),
        ("X_CT0", CT0),
        ("DB_ENABLED", "true"),
        ("DB_PASSWORD", "motdepassebase"),
        ("DB_HOST", "127.0.0.1"),
        ("DB_PORT", "1"),
    ]);
    let mut seen = String::new();
    for (tool, arguments) in [
        ("x_scrape_status", json!({})),
        ("x_auth_status", json!({})),
        ("x_auth_status", json!({ "verify": true })),
        ("scrape_x_search", json!({ "query": "a" })),
        ("like_x_tweet", json!({ "tweet_id": "1" })),
        ("x_auth_logout", json!({})),
    ] {
        seen.push_str(&server.call(tool, arguments).1.to_string());
    }
    assert!(seen.contains("environment"), "{seen}");
    for secret in [AUTH_TOKEN, CT0, "motdepassebase"] {
        assert!(!seen.contains(secret), "{seen}");
    }
}

#[test]
fn other_sites_cannot_reach_the_server() {
    let server = TestServer::start(&[]);
    assert_eq!(
        server.post(list_tools(), &[("Host", "evil.example.com")]).0,
        421
    );
    assert_eq!(
        server
            .post(list_tools(), &[("Origin", "https://evil.example.com")])
            .0,
        403
    );
}

#[test]
fn a_bearer_token_is_required_once_set() {
    let server = TestServer::start(&[("MCP_BEARER_TOKEN", BEARER)]);
    assert_eq!(server.post(list_tools(), &[]).0, 401);
    assert_eq!(
        server
            .post(list_tools(), &[("Authorization", "Bearer faux")])
            .0,
        401
    );
    let client = server.client().bearer(BEARER);
    let tools = client.list_tools().unwrap();
    assert_eq!(
        tools["tools"].as_array().unwrap().len(),
        EXPECTED_TOOL_COUNT
    );
    assert_eq!(
        client.call_tool("x_scrape_status", json!({})).unwrap()["status"],
        "online"
    );
}

#[test]
fn unsafe_or_impossible_addresses_are_refused() {
    let runtime = Runtime::new().unwrap();
    let refusal = |vars: &[(&str, &str)]| {
        let config = Arc::new(config(vars));
        let state = XTools::new(config.clone()).unwrap();
        match runtime.block_on(server::bind(&config.http, &state, false)) {
            Ok(_) => panic!("accepté : {vars:?}"),
            Err(error) => format!("{error:#}"),
        }
    };
    assert!(refusal(&[("FASTMCP_HOST", "0.0.0.0")]).contains("MCP_BEARER_TOKEN"));
    assert!(refusal(&[("MCP_BEARER_TOKEN", "court")]).contains("24 caractères"));
    // A wildcard listener too: Windows would let us bind beside it.
    for host in [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED] {
        let holder = std::net::TcpListener::bind((host, 0)).unwrap();
        let port = holder.local_addr().unwrap().port().to_string();
        let error = refusal(&[("FASTMCP_PORT", &port)]);
        assert!(
            error.contains("déjà utilisé") && error.contains(&port),
            "{error}"
        );
        assert!(holder.local_addr().is_ok());
    }
}

#[test]
fn localhost_listens_on_both_families() {
    let probe = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let server = TestServer::start(&[
        ("FASTMCP_HOST", "localhost"),
        ("FASTMCP_PORT", &port.to_string()),
    ]);
    let ips: Vec<_> = server.addresses.iter().map(SocketAddr::ip).collect();
    assert_eq!(ips[0], Ipv4Addr::LOCALHOST);
    if std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
        assert_eq!(ips[1..], [Ipv6Addr::LOCALHOST]);
    }
    for host in ips
        .iter()
        .map(|ip| SocketAddr::new(*ip, port).to_string())
        .chain([format!("localhost:{port}")])
    {
        let tools = Client::new(format!("http://{host}/mcp")).list_tools();
        assert!(tools.is_ok(), "{host} : {tools:?}");
    }
}

#[test]
fn stopping_frees_the_port() {
    let mut server = TestServer::start(&[]);
    server.client().list_tools().unwrap();
    let started = Instant::now();
    server.stop();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    std::net::TcpListener::bind(server.addresses[0]).unwrap();
}

/// Runs the binary away from the user's files and variables.
fn cli(arguments: &[&str]) -> (bool, String) {
    let root = temp_root();
    std::fs::write(
        root.join(".env"),
        "OBSCURA_PATH=absent/obscura.exe\nX_AUTO_LOGIN=false\n",
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_x-mcp"));
    command.args(arguments).current_dir(&root).env_clear();
    for name in [
        "SystemRoot",
        "PATH",
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let output = command.output().unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn the_cli_reports_an_unusable_configuration() {
    for arguments in [&["status"][..], &["--check"]] {
        let (success, text) = cli(arguments);
        assert!(!success);
        for expected in [
            "http://localhost:3142/mcp",
            "Obscura présent : NON",
            "Session X       : aucune",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }
    let (success, text) = cli(&["logout"]);
    assert!(success, "{text}");
    // Cookies given as arguments would be visible to other programs.
    assert!(!cli(&["import-cookies", "a", "b"]).0);
}
