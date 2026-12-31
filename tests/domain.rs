//! Domain layer. Expected numbers come from running the original TypeScript functions.
use axum::{Json, Router, extract::Query, routing::get};
use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, time::Instant};
use x_mcp::{
    config::{Config, DbConfig, parse_dotenv},
    db::Db,
    enhancer::{Enhancer, analyze_sentiment, extract_symbols, refine_financial_terms},
    types::*,
    vectors::{VectorConfig, VectorInput, generate_vector_8d},
};

struct Case {
    title: &'static str,
    content: &'static str,
    age_hours: f64,
    vix: Option<f64>,
    state: MarketState,
    sentiment: Sentiment,
    symbols: &'static [&'static str],
    vector: NewsVector8D,
}

#[rustfmt::skip]
fn cases() -> Vec<Case> {
    use MarketState::{Ranging, Trending, Volatile};
    use Sentiment::*;
    let case = |title, content, age_hours, vix, state, sentiment, symbols, vector| Case {
        title, content, age_hours, vix, state, sentiment, symbols, vector,
    };
    vec![
        case(
            "BREAKING: Fed cuts rates",
            "BREAKING: Fed cuts rates, $SPY and #SP500 surge higher 🚀",
            0.0, Some(22.5), Trending, Bullish, &["SPY", "ES"],
            [1.0, 0.6, 0.44999999999999996, 0.5, 0.20833333333333334, 1.0, 0.4, 1.0],
        ),
        case(
            "Bitcoin crash",
            "Bitcoin crash deepens, $btc down 8% as fear grows #Bitcoin #ETH",
            6.0, Some(45.0), Volatile, Bearish, &["BTC", "ETH"],
            [-1.0, 0.6, 0.15, 0.5, 0.5, -0.5, 0.4, 0.5],
        ),
        case(
            "Bonjour", "Bonjour à tous, café ☕",
            24.0, None, MarketState::Unknown, Neutral, &[],
            [0.0, 0.5, 0.01875, 0.5, 0.0, 0.0, 0.4, 0.0625],
        ),
        case(
            "Ethereum",
            "Ethereum and S&P 500 options: gamma squeeze, put call hedge, implied volatility, vix skew",
            1.5, Some(12.0), Ranging, Neutral, &["ETH", "ES"],
            [0.0, 0.7, 0.2522689245761144, 0.5, 1.0, 0.0, 0.4, 0.8408964152537146],
        ),
        case(
            "", "",
            3.0, Some(0.0), MarketState::Unknown, Neutral, &[],
            [0.0, 0.5, 0.21213203435596423, 0.5, 0.0, 0.0, 0.4, 0.7071067811865475],
        ),
        case(
            "CPI inflation war",
            "FOMC powell interest rate decision rate hike cpi ppi gdp nfp tariff crisis halt default",
            12.0, None, MarketState::Unknown, Neutral, &[],
            [0.0, 1.0, 0.075, 0.5, 0.0, 0.0, 0.4, 0.25],
        ),
        case(
            "Update",
            "Just in: live update, latest now, urgent alert flash #ES_F #Gold #OIL $ESLONGNAME",
            0.5, Some(31.7), Trending, Bullish, &["ESLONG", "GC", "CL"],
            [1.0, 0.5, 1.0, 0.5, 0.36166666666666664, 1.0, 0.4, 0.9438743126816935],
        ),
        case(
            "Sell",
            "Sell the rally? Short squeeze breakdown vs breakout İSTANBUL $A $1000 #QQQ $NQ",
            48.0, Some(18.0), Ranging, Bearish, &["NQ"],
            [-0.3333333333333333, 0.5, 0.0011718750000000002, 0.5, 0.23333333333333334, -0.5, 0.4,
             0.003906250000000001],
        ),
    ]
}

#[test]
fn matches_typescript_vectors_symbols_and_sentiment() {
    for case in cases() {
        assert_eq!(
            analyze_sentiment(case.content),
            case.sentiment,
            "{}",
            case.content
        );
        assert_eq!(
            extract_symbols(case.content),
            case.symbols,
            "{}",
            case.content
        );
        let age = TimeDelta::milliseconds((case.age_hours * 3_600_000.0) as i64);
        let vector = generate_vector_8d(
            &VectorInput {
                title: case.title,
                content: case.content,
                category: NewsCategory::Tweet,
                sentiment: case.sentiment,
                impact: 2,
                source_tier: 3,
                timestamp: &PreciseTimestamp::from_date(Utc::now() - age, false),
            },
            &VectorConfig {
                current_vix: case.vix,
                market_state: case.state,
                fear_gauge: None,
            },
        );
        for (i, (actual, expected)) in vector.iter().zip(case.vector).enumerate() {
            // Urgency and recency depend on the clock.
            let tolerance = if i == 2 || i == 7 { 1e-3 } else { 1e-15 };
            assert!(
                (actual - expected).abs() <= tolerance,
                "{}: [{i}] is {actual}, expected {expected}",
                case.content,
            );
        }
    }
}

#[test]
fn matches_typescript_glossary() {
    for (text, expected) in [
        (
            "Le Marché du taureau et les OURS, ours ours!",
            "Le Bull Market et les Bears, Bears Bears!",
        ),
        (
            "compression courte: taux d'intérêt en augmentation",
            "Short Squeeze: Taux en Pump",
        ),
        (
            "faucon,colombe;faucons colombes éours oursé",
            "Hawkish,Dovish;faucons colombes éours oursé",
        ),
        (
            "Réserve fédérale; rendement/spread et contrats à terme",
            "FED; Yield/Spread et Futures",
        ),
        (
            "marché de l'ours, l'ours; l'objectif de cours; les actions et résultats",
            "Bear Market, l'Bears; l'Target; les Actions et Earnings",
        ),
        (
            "effondrement diminution clôture CLÔTURE liquidation confiance",
            "Crash Dump Close Close Liquidation Sentiment",
        ),
    ] {
        assert_eq!(refine_financial_terms(text), expected);
    }
}

#[test]
fn timestamps() {
    let parsed = PreciseTimestamp::parse(Some("2026-01-15T07:00:00+01:00"));
    assert_eq!(
        serde_json::to_value(&parsed).unwrap(),
        json!({"utc": "2026-01-15T06:00:00.000Z", "unix_ms": 1_768_456_800_000_i64, "is_inferred": false}),
    );
    for bad in [None, Some(""), Some("il y a 2 h")] {
        let inferred = PreciseTimestamp::parse(bad);
        assert!(inferred.is_inferred);
        assert!((Utc::now().timestamp_millis() - inferred.unix_ms).abs() < 5_000);
    }
}

fn tweet(title: &str, content: &str) -> TweetItem {
    TweetItem {
        id: "1".into(),
        title: title.into(),
        content: content.into(),
        url: "https://x.com/a/status/1".into(),
        timestamp: Some("2026-01-15T06:00:00.000Z".into()),
        author_handle: "a".into(),
        author_name: "A".into(),
        author_avatar: None,
        media: vec!["https://img/1.jpg".into(), "https://img/2.jpg".into()],
    }
}

/// Answers like the translation service, with `reply` applied to the query.
async fn mock_translator(reply: fn(&str) -> Value) -> String {
    let app =
        Router::new().route(
            "/t",
            get(
                move |Query(query): Query<HashMap<String, String>>| async move {
                    Json(reply(&query["q"]))
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/t", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

#[tokio::test]
async fn enhanced_json_shape() {
    let url =
        mock_translator(|_| json!([[["Les taureaux ", "x"], ["montent", null], [null]]])).await;
    let item = Enhancer::with_translate_url(&url)
        .enhance(
            tweet("Bulls rising", "$ES Bulls & rally+up"),
            &VectorConfig::default(),
            None,
        )
        .await;
    let mut json = serde_json::to_value(&item).unwrap();
    assert!(
        json["metadata"]["scraped_at"]
            .take()
            .as_str()
            .unwrap()
            .ends_with('Z')
    );
    assert_eq!(json["vector_8d"].take().as_array().unwrap().len(), 8);
    assert_eq!(
        json,
        json!({
            "id": "1",
            "title": "Les Bulls montent",
            "source": "X (@a)",
            "url": "https://x.com/a/status/1",
            "content": "Les Bulls montent",
            "category": "TWEET",
            "sentiment": "bullish",
            "timestamp": {
                "utc": "2026-01-15T06:00:00.000Z",
                "unix_ms": 1_768_456_800_000_i64,
                "is_inferred": false,
            },
            "vector_8d": null,
            "impact": 2,
            "source_tier": 3,
            "correlation": {"related_symbols": ["ES"], "market_state": "UNKNOWN"},
            "metadata": {
                "scraped_at": null,
                "version": "3.0.0",
                "authorHandle": "a",
                "authorName": "A",
                "authorAvatar": null,
                "mediaUrl": "https://img/1.jpg",
            },
        }),
    );
}

#[tokio::test]
async fn translation_query_is_flattened_and_a_long_text_is_never_cut() {
    let url = mock_translator(|q| json!([[[q, null]]])).await;
    let long = "é🚀".repeat(800);
    let item = Enhancer::with_translate_url(&url)
        .enhance(
            tweet("one\r\n\ntwo & a+b", &long),
            &VectorConfig::default(),
            None,
        )
        .await;
    assert_eq!(item.title, "one two & a+b");
    assert_eq!(item.content, long);
}

#[tokio::test]
async fn a_slow_translation_gives_the_original_tweet_not_an_error() {
    // Accepts the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/t", listener.local_addr().unwrap());
    let item = Enhancer::with_translate_url(&url)
        .enhance_by(
            tweet("les ours", "$ES les ours"),
            &VectorConfig::default(),
            None,
            tokio::time::Instant::now() + std::time::Duration::from_millis(100),
        )
        .await;
    assert_eq!(item.content, "$ES les ours");
    assert_eq!(item.correlation.related_symbols, ["ES"]);
}

#[tokio::test]
async fn translation_falls_back_to_the_original() {
    let unexpected = mock_translator(|_| json!({"error": "quota"})).await;
    let missing = format!("{unexpected}/404");
    for enhancer in [
        Enhancer::new(false),
        Enhancer::with_translate_url(&unexpected),
        Enhancer::with_translate_url(&missing),
        Enhancer::with_translate_url("http://127.0.0.1:1/"),
    ] {
        let item = enhancer
            .enhance(
                tweet("les ours", "les ours\ndorment"),
                &VectorConfig::default(),
                None,
            )
            .await;
        assert_eq!(
            (item.title.as_str(), item.content.as_str()),
            ("les ours", "les ours\ndorment")
        );
    }
}

#[tokio::test]
async fn unreachable_database_gives_empty_fields_and_fails_fast() {
    let db = Db::new(&DbConfig {
        host: "127.0.0.1".into(),
        port: 1,
        database: "none".into(),
        user: "none".into(),
        password: "none".into(),
    })
    .unwrap();
    let config = db.vector_config().await;
    assert!(config.current_vix.is_none() && config.market_state == MarketState::Unknown);

    let start = Instant::now();
    let symbols = ["BTC".to_owned()];
    let correlation = db.correlate(&PreciseTimestamp::parse(None), &symbols).await;
    assert_eq!(
        serde_json::to_value(correlation).unwrap(),
        json!({"related_symbols": ["BTC"], "market_state": "UNKNOWN"}),
    );
    assert!(db.ensure_ready().await.is_err());
    assert_eq!(db.save(&[]).await.unwrap(), 0);
    assert!(
        start.elapsed().as_millis() < 500,
        "later calls must not wait for the connection"
    );
}

/// Needs a disposable PostgreSQL with pgvector: this test creates and drops tables.
/// `X_MCP_TEST_DB_PORT=5999 cargo test --test domain -- --ignored`
#[tokio::test]
#[ignore = "needs a disposable database"]
async fn database_round_trip() {
    let port: u16 = std::env::var("X_MCP_TEST_DB_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let config = DbConfig {
        host: "127.0.0.1".into(),
        port,
        database: "x_mcp_test".into(),
        user: "postgres".into(),
        password: "x_mcp_test".into(),
    };
    let sql =
        format!("host=127.0.0.1 port={port} dbname=x_mcp_test user=postgres password=x_mcp_test");
    let (client, connection) = tokio_postgres::connect(&sql, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
        .batch_execute(
            "CREATE EXTENSION IF NOT EXISTS vector;
             DROP TABLE IF EXISTS enhanced_news, fusion_events, market_snapshots, semantic_context, market_levels;",
        )
        .await
        .unwrap();

    let db = Db::new(&config).unwrap();
    let at = PreciseTimestamp::parse(Some("2026-01-15T06:00:00Z"));
    assert_eq!(
        serde_json::to_value(db.correlate(&at, &[]).await).unwrap(),
        json!({"related_symbols": [], "market_state": "UNKNOWN"}),
        "missing tables",
    );

    client
        .batch_execute(
            "CREATE TABLE fusion_events (id uuid DEFAULT gen_random_uuid(), symbol text, event_time timestamptz);
             CREATE TABLE market_snapshots (symbol varchar(10), last_price numeric(12,2), snapshot_time timestamptz);
             CREATE TABLE semantic_context (symbol varchar(10), market_state text, fear_gauge numeric, recorded_at timestamptz);
             CREATE TABLE market_levels (id serial, symbol text, price numeric);
             INSERT INTO fusion_events (symbol, event_time) VALUES
                 ('ES', '2026-01-15T05:31:00Z'), ('ES', '2026-01-15T05:29:00Z'), ('NQ', '2026-01-15T06:00:00Z');
             INSERT INTO market_snapshots VALUES
                 ('ES', 1, '2026-01-01'), ('ES', 6000.25, '2026-01-02'), ('VIX', 17.5, '2026-01-02');
             INSERT INTO semantic_context VALUES ('ES', 'trending', 0, '2026-01-02');
             INSERT INTO market_levels (symbol, price) VALUES ('ES', 6020), ('ES', 6100), ('NQ', 6000);",
        )
        .await
        .unwrap();
    let found = db.correlate(&at, &["ES".into()]).await;
    assert_eq!(found.fusion_event_ids.as_ref().map(Vec::len), Some(1));
    assert_eq!(found.related_level_ids, Some(vec!["1".into()]));
    assert_eq!(
        (found.price_at_news, found.vix_value),
        (Some(6000.25), Some(17.5))
    );
    assert_eq!(
        (found.market_state, found.fear_gauge),
        (MarketState::Trending, Some(0.0))
    );
    assert_eq!(db.vector_config().await.current_vix, Some(17.5));

    let mut items = Vec::new();
    for (url, content) in [
        ("u1", "$ES up"),
        ("u1", "$ES up"),
        ("u2", "invalid \0 byte"),
        ("u3", "ok"),
    ] {
        let mut tweet = tweet("Titre", content);
        tweet.url = url.into();
        // Old enough for its recency to be below the smallest 32-bit float.
        tweet.timestamp = Some("2020-01-15T06:00:00Z".into());
        items.push(
            Enhancer::new(false)
                .enhance(tweet, &VectorConfig::default(), Some(&db))
                .await,
        );
    }
    assert_eq!(
        db.save(&items).await.unwrap(),
        2,
        "one duplicate, one invalid row"
    );
    assert_eq!(db.save(&items).await.unwrap(), 0);

    let row = client
        .query_one(
            "SELECT category, sentiment, source, impact_level, source_tier, vector_8d::text,
                    published_at = '2020-01-15T06:00:00Z', metadata
             FROM enhanced_news WHERE url = 'u1'",
            &[],
        )
        .await
        .unwrap();
    let text = |i: usize| row.get::<_, String>(i);
    assert_eq!(
        (text(0), text(1), text(2)),
        ("TWEET".into(), "bullish".into(), "X (@a)".into())
    );
    assert_eq!((row.get::<_, i32>(3), row.get::<_, i32>(4)), (2, 3));
    assert_eq!(text(5), "[1,0.5,0,0.5,0,0.75,0.4,0]");
    assert!(row.get::<_, bool>(6));
    assert_eq!(
        row.get::<_, Value>(7),
        serde_json::to_value(&items[0].correlation).unwrap()
    );
}

fn config(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
    let vars = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Config::from_vars(&vars, Path::new("root"))
}

#[test]
fn config_defaults() {
    let config = config(&[
        ("DB_PASSWORD", "unused-unless-enabled"),
        ("X_HANDLE", " "),
        ("FASTMCP_PORT", ""),
    ])
    .unwrap();
    let root = Path::new("root");
    assert_eq!(
        (
            config.http.host.as_str(),
            config.http.port,
            config.http.endpoint.as_str()
        ),
        ("localhost", 3142, "/mcp"),
    );
    assert!(config.http.bearer_token.is_none());
    // The official release, downloaded on first use.
    let managed = config.browser.obscura_path;
    assert!(
        managed
            .parent()
            .unwrap()
            .ends_with("vendor/obscura-v0.3.0-stealth"),
        "{managed:?}"
    );
    assert_eq!(config.browser.max_pages, 3);
    assert!(!config.browser.allow_private_network);
    assert_eq!(config.auth.session_file, root.join("session.dat"));
    assert_eq!(config.auth.login_url, "https://x.com/i/flow/login");
    assert!(config.auth.auto_login && config.auth.login_browser.is_none());
    assert_eq!(config.auth.login_timeout.as_secs(), 600);
    assert!(config.auth.env_cookies.is_none());
    assert!(config.db.is_none() && config.translate);
    assert_eq!(config.log_dir, root.join("logs"));
    assert_eq!(config.log_level, "info");
    assert!(config.log_files.is_empty());
}

#[test]
fn config_values() {
    let config = config(&[
        ("DB_ENABLED", "true"),
        ("DB_PASSWORD", "test"),
        ("X_TRANSLATE", "FALSE"),
        ("X_AUTO_LOGIN", "0"),
        ("X_AUTH_TOKEN", "fake-token"),
        ("X_CT0", " fake-ct0 "),
        ("MCP_BEARER_TOKEN", "fake-bearer"),
        ("OBSCURA_PATH", "bin/obscura"),
        ("LOG_FILES", "a.log, ,b/c.log"),
    ])
    .unwrap();
    let db = config.db.unwrap();
    assert_eq!((db.host.as_str(), db.port), ("localhost", 5432));
    assert_eq!(
        (db.database.as_str(), db.user.as_str()),
        ("financial_analyst", "postgres")
    );
    assert!(!config.translate && !config.auth.auto_login);
    let cookies = config.auth.env_cookies.unwrap();
    assert_eq!(
        (cookies.auth_token.as_str(), cookies.ct0.as_str()),
        ("fake-token", "fake-ct0")
    );
    assert_eq!(config.http.bearer_token.unwrap().as_str(), "fake-bearer");
    let root = Path::new("root");
    assert_eq!(config.browser.obscura_path, root.join("bin/obscura"));
    assert_eq!(config.log_files, [root.join("a.log"), root.join("b/c.log")]);
}

#[test]
fn config_errors_name_the_variable() {
    for (name, value, expected) in [
        ("FASTMCP_PORT", "70000", "FASTMCP_PORT"),
        ("FASTMCP_ENDPOINT", "/other", "FASTMCP_ENDPOINT"),
        ("X_MAX_PAGES", "0", "X_MAX_PAGES"),
        ("X_LOGIN_TIMEOUT_SECS", "-1", "X_LOGIN_TIMEOUT_SECS"),
        ("DB_ENABLED", "maybe", "DB_ENABLED"),
        ("DB_PORT", "abc", "DB_PORT"),
        ("X_TRANSLATE", "maybe", "X_TRANSLATE"),
        ("X_AUTH_TOKEN", "fake", "X_CT0 is missing"),
        ("X_CT0", "fake", "X_AUTH_TOKEN is missing"),
    ] {
        let error = config(&[
            ("DB_ENABLED", "true"),
            ("DB_PASSWORD", "test"),
            (name, value),
        ])
        .err()
        .expect(name);
        assert!(error.to_string().contains(expected), "{error}");
    }
    let missing_pw = config(&[("DB_ENABLED", "true")]).err().unwrap();
    assert!(
        missing_pw.to_string().contains("DB_PASSWORD"),
        "{missing_pw}"
    );
}

#[test]
fn dotenv_follows_node_rules() {
    let vars = parse_dotenv(
        "\u{feff}# comment\r\nA=1\r\nEMPTY=\r\nexport B = two words # note\r\nPATH_=C:\\Users\\x\r\n\
         PW=a$b\\c\r\nQ='a # \"b\"'\r\nD=\"l1\\nl2\"\r\n\r\nLAST=z",
    );
    let expected = [
        ("A", "1"),
        ("EMPTY", ""),
        ("B", "two words"),
        ("PATH_", r"C:\Users\x"),
        ("PW", r"a$b\c"),
        ("Q", "a # \"b\""),
        ("D", "l1\nl2"),
        ("LAST", "z"),
    ];
    assert_eq!(
        vars,
        expected.map(|(k, v)| (k.to_owned(), v.to_owned())).into()
    );
}

#[test]
fn logger_writes_daily_json_files() {
    let dir = std::env::temp_dir().join(format!("x-mcp-log-{}", std::process::id()));
    let vars = HashMap::from([("LOG_FILES".to_owned(), "extra/copy.log".to_owned())]);
    let guard = x_mcp::logger::init(&Config::from_vars(&vars, &dir).unwrap()).unwrap();
    tracing::info!(target: "x_mcp::test", answer = 42, "bonjour");
    tracing::info!(target: "hyper", "too chatty");
    drop(guard);

    for (folder, prefix) in [("logs", "nexus-x."), ("extra", "copy.")] {
        let file = std::fs::read_dir(dir.join(folder))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let name = file.file_name().into_string().unwrap();
        assert!(name.starts_with(prefix) && name.ends_with(".log"), "{name}");
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(
            text.contains(r#""answer":42"#) && !text.contains("too chatty"),
            "{text}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
