//! The scraper against local pages that imitate X. Needs vendor/obscura-v0.3.0-stealth/obscura.exe.
use axum::{
    Router,
    extract::{Path as UrlPath, State},
    http::{StatusCode, Uri},
    response::{Html, IntoResponse, Redirect, Response},
    routing::post,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use x_mcp::{
    auth::{AuthError, AuthState},
    browser::Browser,
    config::BrowserConfig,
    scraper::{Moderation, ProfileUpdate, XScraper},
};

/// A browser per test would be heavy with every test at once.
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

struct Site {
    scenario: &'static str,
    events: Mutex<Vec<String>>,
}

struct Fixture {
    site: Arc<Site>,
    browser: Browser,
    x: XScraper,
    failures: PathBuf,
    base: String,
    _slot: tokio::sync::SemaphorePermit<'static>,
}

impl Fixture {
    async fn new(scenario: &'static str) -> Self {
        let site = Arc::new(Site {
            scenario,
            events: Mutex::default(),
        });
        let app = Router::new()
            .route(
                "/event/{name}",
                post(
                    |State(site): State<Arc<Site>>, UrlPath(name): UrlPath<String>| async move {
                        site.events.lock().unwrap().push(name);
                    },
                ),
            )
            .fallback(page)
            .with_state(site.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self::at(site, base).await
    }

    async fn at(site: Arc<Site>, base: String) -> Self {
        let slot = SLOTS.acquire().await.unwrap();
        let port = base.rsplit(':').next().unwrap();
        let failures =
            std::env::temp_dir().join(format!("x-mcp-scraper-{}-{port}", std::process::id()));
        let browser = Browser::new(BrowserConfig {
            obscura_path: Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("vendor/obscura-v0.3.0-stealth/obscura.exe"),
            proxy: None,
            max_pages: 1,
            idle_timeout: Duration::ZERO,
            max_memory_mb: 0,
            failure_dir: failures.clone(),
            allow_private_network: true,
        });
        let page = browser.new_page(None).await.unwrap();
        let x = XScraper::new(page, failures.clone()).for_tests(&base, 0.1, Duration::from_secs(4));
        Self {
            site,
            browser,
            x,
            failures,
            base,
            _slot: slot,
        }
    }

    fn events(&self) -> Vec<String> {
        self.site.events.lock().unwrap().clone()
    }

    async fn done(self) {
        self.x.close().await;
        self.browser.close().await;
        let _ = std::fs::remove_dir_all(&self.failures);
    }
}

/// Whether the last of "mute" / "unmute" (or "block" / "unblock") was the former.
fn is_on(events: &[String], name: &str) -> bool {
    let undo = format!("un{name}");
    let last = events.iter().rev().find(|e| *e == name || **e == undo);
    last.is_some_and(|e| e == name)
}

async fn page(State(site): State<Arc<Site>>, uri: Uri) -> Response {
    let scenario = site.scenario;
    let signed_out = scenario == "signed-out";
    let segments: Vec<&str> = uri.path().split('/').filter(|s| !s.is_empty()).collect();
    let login = include_str!("fixtures/login.html");
    let status = concat!(
        include_str!("fixtures/status.html"),
        include_str!("fixtures/composer.html")
    );
    let mut signed_in = !signed_out;
    // "web…" scenarios are X's newer interface: no `data-testid`.
    let web = scenario.starts_with("web");
    let content = match segments[..] {
        [
            "i",
            "api",
            ..,
            "ListMemberAdd" | "ListMemberRemove" | "ListUpdate" | "ListDelete",
        ] => {
            let body = r#"{"data":{"list_member_add_v4":{}}}"#;
            return ([("content-type", "application/json")], body).into_response();
        }
        ["i", "api", .., "DeleteTweet"] => {
            let body = match scenario {
                "delete-refused" => r#"{"errors":[{"message":"Not allowed"}]}"#,
                _ => r#"{"data":{"delete_tweet":{}}}"#,
            };
            return ([("content-type", "application/json")], body).into_response();
        }
        ["i", "api", .., "ListCreate"] => {
            let body = r#"{"data":{"list_create_v2":{"list":{"__typename":"List","rest_id":"555","name":"Test","accessibility":"Private"}}}}"#;
            return ([("content-type", "application/json")], body).into_response();
        }
        ["me", "lists"] if web => include_str!("fixtures/web_lists.html"),
        ["i", "lists", "create"] if web => include_str!("fixtures/web_create_list.html"),
        ["i", "lists", _, "info"] if web => include_str!("fixtures/web_edit_list.html"),
        [_] if web && !matches!(segments[0], "home" | "login") => {
            include_str!("fixtures/web_profile.html")
        }
        ["e.svg"] => {
            return (
                [("content-type", "image/svg+xml")],
                "<svg xmlns='http://www.w3.org/2000/svg'/>",
            )
                .into_response();
        }
        [] | ["login"] => {
            signed_in = false;
            login
        }
        ["home"] => match scenario {
            "signed-out" => return Redirect::to("/").into_response(),
            "locked" => return Redirect::to("/account/access").into_response(),
            "suspended" => "<div>Your account is suspended</div>",
            "rate-limited" => {
                return (StatusCode::TOO_MANY_REQUESTS, Html("Rate limit exceeded"))
                    .into_response();
            }
            "maintenance" => return Html("<p>Back soon. Log in later.</p>").into_response(),
            "server-error" => {
                return (StatusCode::BAD_GATEWAY, Html("<h1>502 Bad Gateway</h1>")).into_response();
            }
            // Words alone must not be taken for a state of the session.
            "misleading" => {
                "<article data-testid='tweet'><p>Your account is suspended</p><p>Rate limit exceeded</p></article>"
            }
            _ => "<h1>Home</h1>",
        },
        ["account", "access"] => {
            signed_in = false;
            "<h1>Your account has been locked.</h1><button>Start</button>"
        }
        ["search"] if uri.query() != Some("q=rust%20%26%20caf%C3%A9&f=live") => "wrong query",
        ["search"] if scenario == "empty" => {
            "<div data-testid='emptyState'>No results for \"rust\"</div>"
        }
        ["search"] => include_str!("fixtures/timeline.html"),
        ["i", "lists", "10"] => include_str!("fixtures/timeline.html"),
        ["i", "web", "status", _] if scenario == "logout-midway" => {
            return Redirect::to("/login").into_response();
        }
        ["i", "web", "status", _] if scenario == "public-page" => {
            signed_in = false;
            concat!(
                "<a href='/login'>Log in</a>",
                include_str!("fixtures/status.html"),
                include_str!("fixtures/composer.html")
            )
        }
        ["i", "web", "status", _] if web => include_str!("fixtures/web_status.html"),
        ["i", "web", "status", _] => status,
        ["settings", "profile"] if web => include_str!("fixtures/web_settings_profile.html"),
        ["notifications", "mentions"] if web => include_str!("fixtures/web_empty.html"),
        ["compose", "post"] if web => include_str!("fixtures/web_composer.html"),
        ["compose", "post"] => include_str!("fixtures/composer.html"),
        ["i", "api", .., "CreateTweet"] => {
            let body = r#"{"data":{"create_tweet":{"tweet_results":{"result":{"rest_id":"7"}}}}}"#;
            return ([("content-type", "application/json")], body).into_response();
        }
        ["me", "lists"] | ["i", "lists"] => include_str!("fixtures/lists.html"),
        [
            "i",
            "api",
            ..,
            operation @ ("ListMembers" | "Following" | "Followers"),
        ] => {
            // Followers: the shape of X's older endpoints.
            let user = if operation == "Followers" {
                r#"{"legacy":{"screen_name":"old","name":"Old","followers_count":3}}"#
            } else {
                r#"{"core":{"screen_name":"alice","name":"Alice"},"relationship_counts":{"followers":5,"following":2},"relationship_perspectives":{"following":true}}"#
            };
            let body =
                format!(r#"{{"data":{{"entries":[{{"user_results":{{"result":{user}}}}}]}}}}"#);
            return ([("content-type", "application/json")], body).into_response();
        }
        ["i", "api", .., name, "UserByScreenName"] => {
            let events = site.events.lock().unwrap();
            let body = format!(
                r#"{{"data":{{"user":{{"result":{{"core":{{"screen_name":"{name}","name":"Me"}},"profile_bio":{{"description":"hello"}},"relationship_perspectives":{{"muting":{},"blocking":{}}}}}}}}}}}"#,
                is_on(&events, "mute"),
                is_on(&events, "block"),
            );
            return ([("content-type", "application/json")], body).into_response();
        }
        ["mutes" | "blocks", ..] => {
            let body = r#"{"errors":[{"message":"page does not exist"}]}"#;
            return ([("content-type", "application/json")], body).into_response();
        }
        ["i", "api", ..] => {
            let lists = r#"{"data":{"lists":[{"id_str":"42","name":"Crypto","mode":"Private","member_count":7},{"id_str":"43","name":"Crypto FR","mode":"Public"}]}}"#;
            return ([("content-type", "application/json")], lists).into_response();
        }
        ["i", "lists", "create"] => include_str!("fixtures/create_list.html"),
        ["i", "lists", "77", "info"] => return Redirect::to("/i/lists/78/info").into_response(),
        ["i", "lists", "20"] => include_str!("fixtures/edit_list.html"),
        ["i", "lists", _, "members"] | [_, "following" | "followers"] => {
            include_str!("fixtures/users.html")
        }
        ["settings", "profile"] => include_str!("fixtures/settings_profile.html"),
        ["i", "lists", _, "info"] => include_str!("fixtures/list_info.html"),
        ["i", "lists", ..] => "<h1>List</h1>",
        ["NASA"] => include_str!("fixtures/signed_out_profile.html"),
        ["ghost"] => "<div>This account doesn’t exist</div><div>Try searching for another.</div>",
        ["banned"] => "<div>Account suspended</div>",
        ["broken"] => "<div>Something went wrong. Try reloading.</div>",
        ["quiet"] => "<div>0 posts</div>",
        ["walled"] => return Redirect::to("/login").into_response(),
        ["robots"] => return Html("<title>Just a moment...</title>").into_response(),
        ["two"] if scenario == "batch-logout" => return Redirect::to("/login").into_response(),
        [_] => include_str!("fixtures/profile.html"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let html = include_str!("fixtures/shell.html")
        .replace(
            "{{nav}}",
            if signed_in && web {
                include_str!("fixtures/web_nav.html")
            } else if signed_in {
                include_str!("fixtures/nav.html")
            } else {
                ""
            },
        )
        .replace("{{content}}", content)
        .replace("{{title}}", "Fixture / X")
        .replace("{{scenario}}", scenario)
        .replace("{{user}}", segments.first().unwrap_or(&""));
    let events = site.events.lock().unwrap().clone();
    let entry = |name: &str| match is_on(&events, name) {
        true => format!("un{name}"),
        false => name.to_owned(),
    };
    let html = html
        .replace("{{follow}}", &entry("follow"))
        .replace("{{mute}}", &entry("mute"))
        .replace("{{block}}", &entry("block"));
    Html(html).into_response()
}

fn auth_state<T>(result: anyhow::Result<T>) -> Option<AuthState> {
    let error = result.err().expect("an error was expected");
    error.downcast_ref::<AuthError>().map(|e| e.state)
}

/// Message of an error that must not allow the caller to repeat the operation.
#[track_caller]
fn plain_error<T>(result: anyhow::Result<T>) -> String {
    let error = result.err().expect("an error was expected");
    assert!(!error.is::<AuthError>(), "unexpected AuthError: {error:#}");
    format!("{error:#}")
}

// Session

#[tokio::test]
async fn session_active() {
    for scenario in ["", "misleading"] {
        let f = Fixture::new(scenario).await;
        assert_eq!(
            f.x.auth_state().await.unwrap(),
            (AuthState::Active, Some("me".into())),
            "{scenario}"
        );
        f.done().await;
    }
}

#[tokio::test]
async fn session_problems() {
    for (scenario, expected) in [
        ("signed-out", AuthState::Expired),
        ("locked", AuthState::Locked),
        ("suspended", AuthState::Suspended),
        ("rate-limited", AuthState::RateLimited),
    ] {
        let f = Fixture::new(scenario).await;
        assert_eq!(
            f.x.auth_state().await.unwrap(),
            (expected, None),
            "{scenario}"
        );
        assert_eq!(
            auth_state(f.x.like("222").await),
            Some(expected),
            "{scenario}"
        );
        assert_eq!(
            auth_state(f.x.search("rust", 5).await),
            Some(expected),
            "{scenario}"
        );
        assert!(f.events().is_empty());
        f.done().await;
    }
}

#[tokio::test]
async fn unrecognised_pages_are_not_expired() {
    for scenario in ["maintenance", "server-error"] {
        let f = Fixture::new(scenario).await;
        plain_error(f.x.auth_state().await);
        f.done().await;
    }
}

#[tokio::test]
async fn network_failure_is_not_expired() {
    // Bound, then dropped: nothing listens there any more.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let site = Arc::new(Site {
        scenario: "",
        events: Mutex::default(),
    });
    let f = Fixture::at(site, format!("http://127.0.0.1:{port}")).await;
    plain_error(f.x.auth_state().await);
    plain_error(f.x.send_tweet("hello", None).await);
    f.done().await;
}

#[tokio::test]
async fn signed_out_midway() {
    // Redirected to the login page, or shown the public version of the tweet.
    for scenario in ["logout-midway", "public-page"] {
        let f = Fixture::new(scenario).await;
        assert_eq!(
            auth_state(f.x.like("222").await),
            Some(AuthState::Expired),
            "{scenario}"
        );
        assert_eq!(
            auth_state(f.x.retweet("222").await),
            Some(AuthState::Expired),
            "{scenario}"
        );
        assert_eq!(
            auth_state(f.x.reply("222", "hello").await),
            Some(AuthState::Expired),
            "{scenario}"
        );
        assert!(f.events().is_empty(), "{:?}", f.events());
        f.done().await;
    }
}

// Reading

#[tokio::test]
async fn timeline_scrolls_and_deduplicates() {
    let f = Fixture::new("").await;
    let all = f.x.search("rust & café", 50).await.unwrap().tweets;
    let handles: Vec<_> = all.iter().map(|t| t.author_handle.clone()).collect();
    assert_eq!(
        handles,
        (0..9).map(|i| format!("user{i}")).collect::<Vec<_>>()
    );
    assert_eq!(all[4].author_name, "User 4 🚀");
    assert_eq!(all[4].content, "Tweet 4 🔥");
    assert_eq!(
        all[4].timestamp.as_deref(),
        Some("2024-01-02T03:04:04.000Z")
    );
    assert_eq!(
        all[4].url,
        format!("{}/user4/status/1541815603606036414", f.base)
    );
    assert!(
        all[4]
            .author_avatar
            .as_deref()
            .unwrap()
            .contains("profile_images/4/")
    );

    let list = f.x.list_timeline("10", 5).await.unwrap();
    assert_eq!(list.tweets.len(), 5);
    assert_eq!(list.title, "Fixture / X");
    f.done().await;
}

#[tokio::test]
async fn signed_out_profile() {
    let f = Fixture::new("signed-out").await;
    let tweets = f.x.profile("@NASA", 5).await.unwrap().tweets;
    assert_eq!(tweets.len(), 1, "the post without text is skipped");
    let tweet = &tweets[0];
    assert_eq!(tweet.id, "2138009661886365950");
    assert_eq!(tweet.author_name, "NASA Official");
    assert_eq!(tweet.content, "Shine bright, baby stars. 🌟\nBy @NASAWebb");
    assert_eq!(
        tweet.media,
        ["https://pbs.twimg.com/media/Abc?format=jpg&name=large"]
    );
    assert!(tweet.author_avatar.is_some());
    assert!(tweet.timestamp.is_some());
    f.done().await;
}

#[tokio::test]
async fn empty_is_not_an_error_but_failures_are() {
    let f = Fixture::new("empty").await;
    assert!(
        f.x.search("rust & café", 5)
            .await
            .unwrap()
            .tweets
            .is_empty()
    );
    assert!(f.x.profile("quiet", 5).await.unwrap().tweets.is_empty());
    assert!(plain_error(f.x.profile("ghost", 5).await).contains("introuvable"));
    assert!(plain_error(f.x.profile("banned", 5).await).contains("suspendu"));
    assert!(plain_error(f.x.profile("broken", 5).await).contains("charger"));
    assert!(plain_error(f.x.profile("robots", 5).await).contains("vérification"));
    assert_eq!(
        auth_state(f.x.profile("walled", 5).await),
        Some(AuthState::Expired)
    );
    f.done().await;
}

// Posting

#[tokio::test]
async fn post_is_clicked_exactly_once() {
    let f = Fixture::new("").await;
    let url =
        f.x.send_tweet("Bonjour à tous 🚀\nligne 2 #rust", None)
            .await
            .unwrap();
    assert_eq!(url, format!("{}/me/status/2000000000000000001", f.base));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(f.events(), ["post"]);
    f.done().await;
}

#[tokio::test]
async fn no_toast_means_unknown_state() {
    let f = Fixture::new("no-toast").await;
    let error = plain_error(f.x.send_tweet("hello", None).await);
    assert!(
        error.contains("état inconnu") && error.contains("avant de réessayer"),
        "{error}"
    );
    assert_eq!(f.events(), ["post"]);
    assert_eq!(
        std::fs::read_dir(&f.failures).unwrap().count(),
        1,
        "screenshot"
    );
    f.done().await;
}

#[tokio::test]
async fn logout_after_the_click_is_not_an_auth_error() {
    let f = Fixture::new("logout-on-post").await;
    let error = plain_error(f.x.send_tweet("hello", None).await);
    assert!(error.contains("état inconnu"), "{error}");
    assert_eq!(f.events(), ["post"]);
    f.done().await;
}

#[tokio::test]
async fn duplicate_post() {
    let f = Fixture::new("duplicate").await;
    let error = plain_error(f.x.send_tweet("hello", None).await);
    assert!(error.contains("doublon"), "{error}");
    f.done().await;
}

#[tokio::test]
async fn threads() {
    let text = "mot ".repeat(100);
    let f = Fixture::new("").await;
    let url = f.x.send_tweet(text.trim(), None).await.unwrap();
    assert!(url.ends_with("/2000000000000000001"));
    // The second part answers the first.
    assert_eq!(f.events(), ["post", "reply-2000000000000000001", "post"]);
    f.done().await;

    let f = Fixture::new("thread-breaks").await;
    let error = plain_error(f.x.send_tweet(text.trim(), None).await);
    assert!(
        error.contains("partie 2/2") && error.contains("/me/status/2000000000000000001"),
        "{error}"
    );
    f.done().await;
}

#[tokio::test]
async fn media() {
    let image = std::env::temp_dir().join(format!("x-mcp-media-{}.png", std::process::id()));
    std::fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();

    let f = Fixture::new("").await;
    plain_error(
        f.x.send_tweet("hello", Some(Path::new("nowhere.png")))
            .await,
    );
    assert!(f.events().is_empty());
    f.x.send_tweet("hello", Some(&image)).await.unwrap();
    assert_eq!(f.events(), ["media", "post"]);
    f.done().await;

    let f = Fixture::new("no-preview").await;
    let error = plain_error(f.x.send_tweet("hello", Some(&image)).await);
    assert!(error.contains("aperçu"), "{error}");
    assert_eq!(f.events(), ["media"]);
    f.done().await;
    let _ = std::fs::remove_file(image);
}

#[tokio::test]
async fn reply_and_quote_target_the_right_tweet() {
    let f = Fixture::new("").await;
    f.x.reply("222", "hello").await.unwrap();
    f.x.quote("222", "hello").await.unwrap();
    assert_eq!(f.events(), ["reply-222", "post", "quote-222", "post"]);
    f.done().await;
}

// Interactions

#[tokio::test]
async fn like_retweet_follow() {
    let f = Fixture::new("").await;
    f.x.like("222").await.unwrap();
    f.x.retweet("222").await.unwrap();
    f.x.follow("@alice").await.unwrap();
    assert_eq!(f.events(), ["like-222", "retweet-222", "follow"]);
    f.done().await;
}

#[tokio::test]
async fn unconfirmed_interactions_fail() {
    let f = Fixture::new("ignored").await;
    assert!(plain_error(f.x.like("222").await).contains("non confirmé"));
    assert!(plain_error(f.x.retweet("222").await).contains("non confirmé"));
    assert!(plain_error(f.x.follow("alice").await).contains("non confirmé"));
    assert_eq!(f.events(), ["like-222", "retweet-222", "follow"]);
    f.done().await;

    // The page shows the new state, then takes it back.
    let f = Fixture::new("refused").await;
    assert!(plain_error(f.x.like("222").await).contains("Too many requests"));
    f.done().await;
}

#[tokio::test]
async fn nothing_to_undo_clicks_nothing() {
    let f = Fixture::new("").await;
    f.x.unretweet("222").await.unwrap();
    assert!(f.x.was_unchanged());
    assert!(f.events().is_empty(), "{:?}", f.events());
    f.done().await;
}

#[tokio::test]
async fn a_refused_repost_is_not_a_loading_failure() {
    let f = Fixture::new("repost-refused").await;
    let error = plain_error(f.x.retweet("222").await);
    assert!(
        error.contains("Try reposting") && !error.contains("charger"),
        "{error}"
    );
    assert!(!f.x.was_unchanged());
    assert_eq!(f.events(), ["retweet-222"]);
    f.done().await;
}

#[tokio::test]
async fn deletes_a_tweet_only_when_x_agrees() {
    let f = Fixture::new("").await;
    f.x.delete_tweet("222").await.unwrap();
    assert_eq!(f.events(), ["delete-222"]);
    f.done().await;

    let f = Fixture::new("delete-refused").await;
    let error = plain_error(f.x.delete_tweet("222").await);
    assert!(error.contains("toujours en ligne"), "{error}");
    f.done().await;

    let f = Fixture::new("ignored").await;
    assert!(plain_error(f.x.delete_tweet("222").await).contains("non confirmé"));
    f.done().await;
}

// Lists

#[tokio::test]
async fn reads_lists() {
    let f = Fixture::new("").await;
    let lists = f.x.user_lists().await.unwrap();
    let names: Vec<_> = lists
        .iter()
        .map(|l| (l.id.as_str(), l.name.as_str()))
        .collect();
    assert_eq!(names, [("42", "Crypto"), ("43", "Crypto FR")]);
    f.done().await;
}

#[tokio::test]
async fn creates_and_deletes_lists() {
    let f = Fixture::new("").await;
    assert_eq!(f.x.create_list("Test", "about", true).await.unwrap(), "555");
    f.x.delete_list("42").await.unwrap();
    // The page of another list came up.
    assert!(plain_error(f.x.delete_list("77").await).contains("rien n'a été supprimé"));
    assert_eq!(f.events(), ["create-Test-about-true", "delete-42"]);
    f.done().await;

    let f = Fixture::new("ignored").await;
    assert!(plain_error(f.x.create_list("Test", "", false).await).contains("état inconnu"));
    assert!(plain_error(f.x.delete_list("42").await).contains("état inconnu"));
    f.done().await;
}

#[tokio::test]
async fn adds_to_the_exact_list() {
    for scenario in ["", "no-save"] {
        let f = Fixture::new(scenario).await;
        f.x.add_user_to_list("alice", "crypto").await.unwrap();
        f.x.add_user_to_list("bob", "42").await.unwrap();
        assert!(plain_error(f.x.add_user_to_list("carol", "Cryp").await).contains("absente"));
        assert_eq!(
            f.events(),
            ["add-alice-Crypto", "add-bob-Crypto"],
            "{scenario}"
        );
        f.done().await;
    }
}

#[tokio::test]
async fn batches() {
    let users = ["one", "two", "three", "four"].map(String::from);
    for (scenario, added, failed) in [
        ("batch-refused", vec!["one", "three", "four"], vec!["two"]),
        ("batch-limited", vec!["one", "two"], vec!["three", "four"]),
        ("batch-logout", vec!["one"], vec!["two", "three", "four"]),
    ] {
        let f = Fixture::new(scenario).await;
        let result = f.x.bulk_add_users(&users, "News").await.unwrap();
        assert_eq!(
            (result.added, result.failed),
            (
                added.into_iter().map(String::from).collect(),
                failed.into_iter().map(String::from).collect()
            ),
            "{scenario}"
        );
        f.done().await;
    }

    // Nobody was processed yet: the caller may recover the session and start again.
    let f = Fixture::new("batch-logout").await;
    assert_eq!(
        auth_state(f.x.bulk_add_users(&users[1..], "News").await),
        Some(AuthState::Expired)
    );
    f.done().await;
}

// Accounts and list members

#[tokio::test]
async fn reads_accounts_from_both_shapes() {
    let f = Fixture::new("").await;
    let members = f.x.list_members("42", 10).await.unwrap();
    assert_eq!(members.len(), 1);
    let alice = &members[0];
    assert_eq!(
        (alice.username.as_str(), alice.followers),
        ("alice", Some(5))
    );
    assert_eq!(alice.followed_by_me, Some(true));
    assert_eq!(f.x.following(None, 10).await.unwrap()[0].username, "alice");
    let old = f.x.followers(Some("bob"), 10).await.unwrap();
    assert_eq!(
        (old[0].username.as_str(), old[0].followers),
        ("old", Some(3))
    );
    let me = f.x.account_info(None).await.unwrap();
    assert_eq!((me.username.as_str(), me.bio.as_str()), ("me", "hello"));
    f.done().await;
}

#[tokio::test]
async fn removes_a_list_member_once() {
    let f = Fixture::new("member").await;
    f.x.remove_user_from_list("alice", "Crypto").await.unwrap();
    assert_eq!(f.events(), ["remove-alice-Crypto"]);
    // Not a member of this one: nothing to submit.
    f.x.remove_user_from_list("alice", "News").await.unwrap();
    assert_eq!(f.events().len(), 1);
    f.done().await;
}

#[tokio::test]
async fn updates_a_list() {
    let f = Fixture::new("").await;
    f.x.update_list("20", Some("New"), None, Some(true))
        .await
        .unwrap();
    assert_eq!(f.events(), ["update-New-about-true"]);
    assert!(plain_error(f.x.update_list("20", None, None, None).await).contains("aucun champ"));
    f.done().await;

    let f = Fixture::new("ignored").await;
    let error = plain_error(f.x.update_list("20", Some("New"), None, None).await);
    assert!(error.contains("non confirmé"), "{error}");
    f.done().await;
}

#[tokio::test]
async fn edits_only_the_given_profile_fields() {
    let f = Fixture::new("").await;
    let update = ProfileUpdate {
        bio: Some("hi"),
        ..ProfileUpdate::default()
    };
    f.x.update_profile(update).await.unwrap();
    assert_eq!(f.events(), ["profile-Old Name-hi"]);
    let nothing = f.x.update_profile(ProfileUpdate::default()).await;
    assert!(plain_error(nothing).contains("aucun champ"));
    f.done().await;
}

#[tokio::test]
async fn mutes_and_blocks_once() {
    let f = Fixture::new("").await;
    for action in [Moderation::Mute, Moderation::Mute, Moderation::Unmute] {
        f.x.moderate("alice", action).await.unwrap();
    }
    for action in [Moderation::Block, Moderation::Unblock] {
        f.x.moderate("alice", action).await.unwrap();
    }
    assert_eq!(f.events(), ["mute", "unmute", "block", "unblock"]);
    f.done().await;

    let f = Fixture::new("ignored").await;
    let error = plain_error(f.x.moderate("alice", Moderation::Mute).await);
    assert!(error.contains("non confirmé"), "{error}");
    f.done().await;
}

#[tokio::test]
async fn an_applied_action_succeeds_despite_the_http_answer() {
    let f = Fixture::new("refused-answer").await;
    for action in [Moderation::Mute, Moderation::Block, Moderation::Unblock] {
        f.x.moderate("alice", action).await.unwrap();
    }
    assert_eq!(f.events(), ["mute", "block", "unblock"]);
    f.done().await;
}

// The newer interface

#[tokio::test]
async fn web_follows_and_unfollows() {
    let f = Fixture::new("web").await;
    f.x.follow("alice").await.unwrap();
    f.x.follow("alice").await.unwrap();
    f.x.unfollow("alice").await.unwrap();
    f.x.unfollow("alice").await.unwrap();
    assert_eq!(f.events(), ["follow", "unfollow"]);
    f.done().await;

    // A protected account: the request stays pending, and can be withdrawn.
    let f = Fixture::new("web-protected").await;
    f.x.follow("alice").await.unwrap();
    f.x.unfollow("alice").await.unwrap();
    assert_eq!(f.events(), ["follow", "unfollow"]);
    f.done().await;

    let f = Fixture::new("web-ignored").await;
    assert!(plain_error(f.x.follow("alice").await).contains("non confirmé"));
    f.done().await;
}

#[tokio::test]
async fn web_reads_and_fills_lists() {
    let f = Fixture::new("web").await;
    let lists = f.x.user_lists().await.unwrap();
    assert_eq!(lists.len(), 2);
    assert_eq!(
        (lists[0].id.as_str(), lists[0].name.as_str()),
        ("2138446894301098033", "x-mcp")
    );
    assert_eq!(
        (lists[0].mode.as_str(), lists[0].member_count),
        ("Private", Some(1))
    );
    f.x.add_user_to_list("alice", "x-mcp").await.unwrap();
    f.x.add_user_to_list("bob", "2138446894301098033")
        .await
        .unwrap();
    // The button's own word is not a list.
    assert!(plain_error(f.x.add_user_to_list("carol", "Add").await).contains("absente"));
    assert_eq!(f.events(), ["add-alice-x-mcp", "add-bob-x-mcp"]);
    f.done().await;

    let f = Fixture::new("web-member").await;
    f.x.add_user_to_list("alice", "x-mcp").await.unwrap();
    f.x.remove_user_from_list("alice", "x-mcp").await.unwrap();
    assert_eq!(f.events(), ["remove-alice-x-mcp"]);
    f.done().await;

    let f = Fixture::new("web-ignored").await;
    let error = plain_error(f.x.add_user_to_list("alice", "x-mcp").await);
    assert!(error.contains("non confirmé"), "{error}");
    f.done().await;
}

#[tokio::test]
async fn web_creates_updates_and_deletes_lists() {
    let f = Fixture::new("web").await;
    assert_eq!(f.x.create_list("Test", "about", true).await.unwrap(), "555");
    f.x.update_list("42", Some("New"), None, Some(true))
        .await
        .unwrap();
    // Already so: nothing to save.
    f.x.update_list("42", Some("Old"), Some("about"), Some(false))
        .await
        .unwrap();
    f.x.delete_list("42").await.unwrap();
    assert_eq!(
        f.events(),
        [
            "create-Test-about-true",
            "update-New-about-true",
            "delete-42"
        ]
    );
    f.done().await;

    let f = Fixture::new("web-ignored").await;
    let error = plain_error(f.x.update_list("42", Some("New"), None, None).await);
    assert!(error.contains("non confirmé"), "{error}");
    assert!(plain_error(f.x.delete_list("42").await).contains("état inconnu"));
    f.done().await;
}

#[tokio::test]
async fn web_posts_with_media() {
    let image = std::env::temp_dir().join(format!("x-mcp-web-media-{}.png", std::process::id()));
    std::fs::write(&image, b"png").unwrap();
    let f = Fixture::new("web").await;
    let url =
        f.x.send_tweet("bonjour à tous", Some(&image))
            .await
            .unwrap();
    assert!(url.ends_with("/i/web/status/7"), "{url}");
    assert_eq!(f.events(), ["media", "post-bonjour_à_tous"]);
    let _ = std::fs::remove_file(&image);
    f.done().await;
}

#[tokio::test]
async fn web_edits_the_profile() {
    let f = Fixture::new("web").await;
    let update = ProfileUpdate {
        bio: Some("hi"),
        ..ProfileUpdate::default()
    };
    f.x.update_profile(update).await.unwrap();
    assert_eq!(f.events(), ["profile-Old Name-hi"]);
    f.done().await;
}

#[tokio::test]
async fn web_changes_the_avatar_and_banner() {
    let image = std::env::temp_dir().join(format!("x-mcp-avatar-{}.jpg", std::process::id()));
    image::RgbImage::new(640, 480).save(&image).unwrap();
    let f = Fixture::new("web").await;
    let update = ProfileUpdate {
        avatar: Some(&image),
        banner: Some(&image),
        ..ProfileUpdate::default()
    };
    f.x.update_profile(update).await.unwrap();
    assert_eq!(
        f.events(),
        [
            "image-banner-1500x500",
            "image-avatar-400x400",
            "profile-Old Name-"
        ]
    );
    // Refused before anything is opened.
    std::fs::write(&image, b"not an image").unwrap();
    let error = plain_error(f.x.update_profile(update).await);
    assert!(error.contains("illisible"), "{error}");
    let _ = std::fs::remove_file(&image);
    f.done().await;
}

#[tokio::test]
async fn web_reads_an_empty_page() {
    let f = Fixture::new("web").await;
    let timeline = f.x.notifications(true, 5).await.unwrap();
    assert!(timeline.tweets.is_empty());
    f.done().await;
}

#[tokio::test]
async fn web_reads_the_tweet_of_a_status_page() {
    let f = Fixture::new("web-status").await;
    for id in ["222", "223"] {
        let thread = f.x.tweet_thread(id, 5).await.unwrap();
        let tweet = thread.tweet.expect("tweet of the page");
        assert_eq!(tweet.id, id);
        assert_eq!(tweet.author_handle, "focal");
        assert_eq!(tweet.author_name, "Focal Name");
        assert_eq!(tweet.content, "Main text");
        assert_eq!(thread.ancestors.len(), 1);
        assert_eq!(thread.ancestors[0].id, "111");
        assert_eq!(thread.replies.len(), 1);
        assert_eq!(thread.replies[0].id, "333");
        assert_eq!(thread.replies[0].content, "Reply");
    }
    f.done().await;
}
