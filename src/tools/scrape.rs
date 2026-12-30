//! Tools that read timelines, enrich the tweets and optionally store them.
use super::{
    DB_TIMEOUT, Registrar, XTools, read_only,
    run::{Access, bounded, now},
    validate,
};
use crate::{
    scraper::{Timeline, TweetThread, XScraper},
    types::{NewsCategory, TweetItem},
    vectors::VectorConfig,
};
use anyhow::{Result, anyhow};
use futures_util::{StreamExt, stream};
use litemcp::{
    protocol::CallToolResult,
    zod::{self, describe},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

pub const SCRAPE_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Tweets enhanced at once; each may call the translation service.
const ENHANCE_CONCURRENCY: usize = 4;

#[derive(Deserialize)]
struct SearchParams {
    query: String,
    limit: f64,
    save_to_db: bool,
}

#[derive(Deserialize)]
struct ProfileParams {
    username: String,
    limit: f64,
    save_to_db: bool,
}

#[derive(Deserialize)]
struct ListParams {
    list_id: String,
    limit: f64,
    save_to_db: bool,
}

#[derive(Deserialize)]
struct TweetThreadParams {
    tweet_id: String,
    limit: f64,
    save_to_db: bool,
}

#[derive(Deserialize)]
struct HomeParams {
    limit: f64,
    save_to_db: bool,
}

#[derive(Deserialize)]
struct NotificationsParams {
    limit: f64,
    mentions_only: bool,
    save_to_db: bool,
}

/// `subject` plus the two parameters common to all scrapes.
fn schema(subject: &str, description: &str, limit_advice: &str) -> zod::Obj {
    let limit = format!("Nombre maximum de tweets, ramené entre 1 et 100. {limit_advice}");
    let save =
        "Enregistre les tweets dans PostgreSQL pour l'historique et l'analyse de corrélation.";
    zod::object()
        .field(subject, describe(description, zod::string()))
        .opt("limit", describe(limit.trim(), zod::number()).default(10))
        .opt("save_to_db", describe(save, zod::boolean()).default(false))
}

pub fn register(registrar: Registrar) -> Registrar {
    registrar
        .tool(
            "scrape_x_search",
            read_only("Rechercher des tweets"),
            "Recherche des tweets sur X et les renvoie enrichis (symboles, sentiment, traduction \
             française, vecteur). Utilisez des cashtags ($NVDA) ou des expressions précises \
             (\"fed rate cut\") plutôt que des mots génériques comme \"AI\". Utile pour repérer \
             tôt les nouvelles qui font bouger les marchés.",
            schema(
                "query",
                "Requête de recherche, par exemple \"$ES\" ou \"inflation\". Préférez les \
                 cashtags pour la finance.",
                "Restez sous 50 pour limiter le risque de blocage.",
            ),
            XTools::scrape_x_search,
        )
        .tool(
            "scrape_x_profile",
            read_only("Lire un profil"),
            "Lit les tweets récents d'un profil X, enrichis comme scrape_x_search. Fonctionne \
             aussi sans session X, avec un choix de tweets plus limité. Convient aux comptes \
             d'information comme DeItaone ou les banques centrales. N'interrogez pas le même \
             profil toutes les cinq minutes : X peut limiter la session. Pour suivre plusieurs \
             comptes, préférez une liste et scrape_x_list.",
            schema(
                "username",
                "Nom d'utilisateur X sans @, par exemple \"elonmusk\".",
                "De 5 à 20 est le plus stable.",
            ),
            XTools::scrape_x_profile,
        )
        .tool(
            "scrape_x_list",
            read_only("Lire une liste"),
            "Lit les tweets d'une liste X, enrichis comme scrape_x_search. C'est la source la \
             plus stable : elle contourne l'algorithme et se limite aux comptes choisis. Il faut \
             l'ID numérique de la liste : obtenez-le avec list_user_lists, ne le devinez pas.",
            schema(
                "list_id",
                "ID numérique de la liste, par exemple \"12345678\".",
                "",
            ),
            XTools::scrape_x_list,
        )
        .tool(
            "scrape_x_tweet",
            read_only("Lire un tweet et ses commentaires"),
            "Ouvre un tweet précis, son fil parent (ancestors) et ses commentaires/réponses \
             (replies), en cliquant automatiquement sur « Afficher plus de réponses ». Pour \
             naviguer dans les commentaires d'un commentaire (réponses imbriquées), rappelez \
             scrape_x_tweet avec l'id de la réponse ; pour y répondre, utilisez reply_to_x_tweet.",
            schema(
                "tweet_id",
                "ID numérique du tweet ou du commentaire à inspecter",
                "Par défaut 10 réponses.",
            ),
            XTools::scrape_x_tweet,
        )
        .tool(
            "scrape_x_home",
            read_only("Lire le fil d'accueil"),
            "Lit les tweets récents du fil d'accueil (/home) du compte connecté, enrichis comme \
             scrape_x_search. Permet de parcourir X comme un humain avant d'ouvrir des discussions \
             avec scrape_x_tweet ou d'interagir.",
            zod::object()
                .opt(
                    "limit",
                    describe("Nombre maximum de tweets, ramené entre 1 et 100.", zod::number())
                        .default(10),
                )
                .opt(
                    "save_to_db",
                    describe(
                        "Enregistre les tweets dans PostgreSQL pour l'historique et l'analyse de corrélation.",
                        zod::boolean(),
                    )
                    .default(false),
                ),
            XTools::scrape_x_home,
        )
        .tool(
            "scrape_x_notifications",
            read_only("Lire les notifications et mentions"),
            "Lit les mentions et réponses adressées au compte connecté (/notifications/mentions \
             ou /notifications). Utile pour repérer les nouveaux commentaires et y répondre avec \
             scrape_x_tweet puis reply_to_x_tweet.",
            zod::object()
                .opt(
                    "limit",
                    describe("Nombre maximum de tweets, ramené entre 1 et 100.", zod::number())
                        .default(10),
                )
                .opt(
                    "mentions_only",
                    describe(
                        "Lire uniquement les mentions et réponses (/notifications/mentions)",
                        zod::boolean(),
                    )
                    .default(true),
                )
                .opt(
                    "save_to_db",
                    describe(
                        "Enregistre les tweets dans PostgreSQL pour l'historique et l'analyse de corrélation.",
                        zod::boolean(),
                    )
                    .default(false),
                ),
            XTools::scrape_x_notifications,
        )
}

struct Scraped {
    tweets: Vec<Value>,
    title: String,
    /// `None` when saving was not requested.
    saved: Option<Result<u64>>,
}

impl XTools {
    async fn scrape_x_search(&self, p: SearchParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let query = validate::text("query", &p.query)?;
            let limit = validate::limit(p.limit);
            let read = async |x: &XScraper| x.search(query, limit).await;
            let scraped = self.scrape(Access::Read, p.save_to_db, ct, read).await?;
            Ok(output("scrape_x_search", ("query", query), false, scraped))
        };
        self.respond("scrape_x_search", result.await)
    }

    async fn scrape_x_profile(&self, p: ProfileParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let username = validate::username(&p.username)?;
            let limit = validate::limit(p.limit);
            let read = async |x: &XScraper| x.profile(username, limit).await;
            let scraped = self
                .scrape(Access::PublicRead, p.save_to_db, ct, read)
                .await?;
            Ok(output(
                "scrape_x_profile",
                ("username", username),
                false,
                scraped,
            ))
        };
        self.respond("scrape_x_profile", result.await)
    }

    async fn scrape_x_list(&self, p: ListParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("list_id", &p.list_id)?;
            let limit = validate::limit(p.limit);
            let read = async |x: &XScraper| x.list_timeline(id, limit).await;
            let scraped = self.scrape(Access::Read, p.save_to_db, ct, read).await?;
            Ok(output("scrape_x_list", ("list_id", id), true, scraped))
        };
        self.respond("scrape_x_list", result.await)
    }

    async fn scrape_x_home(&self, p: HomeParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let limit = validate::limit(p.limit);
            let read = async |x: &XScraper| x.home(limit).await;
            let scraped = self.scrape(Access::Read, p.save_to_db, ct, read).await?;
            Ok(output("scrape_x_home", ("feed", "home"), false, scraped))
        };
        self.respond("scrape_x_home", result.await)
    }

    async fn scrape_x_notifications(
        &self,
        p: NotificationsParams,
        ct: &CancellationToken,
    ) -> CallToolResult {
        let result = async {
            let limit = validate::limit(p.limit);
            let mentions_only = p.mentions_only;
            let read = async |x: &XScraper| x.notifications(mentions_only, limit).await;
            let scraped = self.scrape(Access::Read, p.save_to_db, ct, read).await?;
            let feed = if mentions_only {
                "mentions"
            } else {
                "notifications"
            };
            Ok(output(
                "scrape_x_notifications",
                ("feed", feed),
                false,
                scraped,
            ))
        };
        self.respond("scrape_x_notifications", result.await)
    }

    async fn scrape_x_tweet(&self, p: TweetThreadParams, ct: &CancellationToken) -> CallToolResult {
        let result = async {
            let id = validate::id("tweet_id", &p.tweet_id)?;
            let limit = validate::limit(p.limit);
            let deadline = Instant::now() + SCRAPE_TIMEOUT;
            let TweetThread {
                ancestors,
                tweet,
                replies,
                title,
            } = self
                .on_x(Access::PublicRead, SCRAPE_TIMEOUT, ct, async |x| {
                    x.tweet_thread(id, limit).await
                })
                .await?;
            let ancestor_count = ancestors.len();
            let has_focal = tweet.is_some();
            let mut combined: Vec<TweetItem> =
                Vec::with_capacity(ancestor_count + usize::from(has_focal) + replies.len());
            combined.extend(ancestors);
            if let Some(focal) = tweet {
                combined.push(focal);
            }
            combined.extend(replies);
            let scraped = self
                .enhance_and_save(combined, title, p.save_to_db, deadline, ct)
                .await?;
            let mut iter = scraped.tweets.into_iter();
            let ancestors: Vec<Value> = iter.by_ref().take(ancestor_count).collect();
            let focal: Value = if has_focal {
                iter.next().unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            let replies: Vec<Value> = iter.collect();
            let mut metadata = json!({
                "tool": "scrape_x_tweet",
                "tweet_id": id,
                "title": scraped.title,
                "category": NewsCategory::Tweet,
                "scraped_at": now(),
                "ancestors_count": ancestors.len(),
                "replies_count": replies.len(),
                "saved_to_db": matches!(scraped.saved, Some(Ok(1..))),
            });
            if let Some(saved) = scraped.saved {
                metadata["saved_count"] = saved.as_ref().copied().unwrap_or(0).into();
                if let Err(error) = saved {
                    tracing::error!("scrape_x_tweet : enregistrement impossible : {error:#}");
                    metadata["db_error"] = format!("{error:#}").into();
                }
            }
            Ok(json!({
                "tweet": focal,
                "ancestors": ancestors,
                "replies": replies,
                "metadata": metadata,
            }))
        };
        self.respond("scrape_x_tweet", result.await)
    }

    async fn scrape(
        &self,
        access: Access,
        save: bool,
        ct: &CancellationToken,
        read: impl AsyncFn(&XScraper) -> Result<Timeline>,
    ) -> Result<Scraped> {
        let deadline = Instant::now() + SCRAPE_TIMEOUT;
        let Timeline { tweets, title } = self.on_x(access, SCRAPE_TIMEOUT, ct, read).await?;
        self.enhance_and_save(tweets, title, save, deadline, ct)
            .await
    }

    async fn enhance_and_save(
        &self,
        tweets: Vec<TweetItem>,
        title: String,
        save: bool,
        deadline: Instant,
        ct: &CancellationToken,
    ) -> Result<Scraped> {
        let db = self.ready_db().await;
        let config = match &db {
            Ok(db) => timeout(DB_TIMEOUT, db.vector_config())
                .await
                .unwrap_or_default(),
            Err(error) => {
                if self.db.is_some() {
                    tracing::warn!("lecture sans base de données : {error:#}");
                }
                VectorConfig::default()
            }
        };

        let lookup = db.as_ref().ok().copied();
        let enhance = stream::iter(tweets)
            .map(|tweet| self.enhancer.enhance(tweet, &config, lookup))
            .buffered(ENHANCE_CONCURRENCY)
            .collect::<Vec<_>>();
        let items = bounded(deadline, ct, async { Ok(enhance.await) })
            .await
            .map_err(|stop| anyhow!("{stop} pendant l'enrichissement des tweets"))?;

        let saved = match (save, db) {
            (false, _) => None,
            (true, Err(error)) => Some(Err(error)),
            (true, Ok(db)) => Some(timeout(SAVE_TIMEOUT, db.save(&items)).await.unwrap_or_else(
                |_| {
                    Err(anyhow!(
                        "délai dépassé pendant l'enregistrement, qui a pu aboutir"
                    ))
                },
            )),
        };
        let tweets = items
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()?;
        Ok(Scraped {
            tweets,
            title,
            saved,
        })
    }
}

fn output(tool: &str, (key, subject): (&str, &str), titled: bool, scraped: Scraped) -> Value {
    let Scraped {
        tweets,
        title,
        saved,
    } = scraped;
    let mut metadata = json!({ "tool": tool, key: subject });
    if titled {
        let title = if title.is_empty() {
            format!("List {subject}")
        } else {
            title
        };
        metadata["title"] = title.into();
    }
    metadata["category"] = json!(NewsCategory::Tweet);
    metadata["scraped_at"] = now().into();
    metadata["count"] = tweets.len().into();
    metadata["saved_to_db"] = matches!(saved, Some(Ok(1..))).into();
    if let Some(saved) = saved {
        metadata["saved_count"] = saved.as_ref().copied().unwrap_or(0).into();
        if let Err(error) = saved {
            tracing::error!("{tool} : enregistrement impossible : {error:#}");
            metadata["db_error"] = format!("{error:#}").into();
        }
    }
    json!({ "tweets": tweets, "metadata": metadata })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scraped(saved: Option<Result<u64>>) -> Scraped {
        Scraped {
            tweets: vec![json!({"id": "1"})],
            title: String::new(),
            saved,
        }
    }

    #[test]
    fn metadata_keeps_the_typescript_keys_in_order() {
        let value = output("scrape_x_list", ("list_id", "42"), true, scraped(None));
        let keys: Vec<_> = value["metadata"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            keys,
            [
                "tool",
                "list_id",
                "title",
                "category",
                "scraped_at",
                "count",
                "saved_to_db"
            ]
        );
        assert_eq!(value["metadata"]["title"], "List 42");
        assert_eq!(value["metadata"]["category"], "TWEET");
    }

    #[test]
    fn a_failed_save_still_returns_the_tweets() {
        let failed = scraped(Some(Err(anyhow!("connexion refusée"))));
        let value = output("scrape_x_search", ("query", "$ES"), false, failed);
        assert_eq!(value["tweets"][0]["id"], "1");
        assert_eq!(value["metadata"]["saved_to_db"], false);
        assert_eq!(value["metadata"]["saved_count"], 0);
        assert_eq!(value["metadata"]["db_error"], "connexion refusée");
    }

    #[test]
    fn saved_to_db_means_rows_were_added() {
        for (count, expected) in [(0, false), (3, true)] {
            let value = output("t", ("query", "q"), false, scraped(Some(Ok(count))));
            assert_eq!(value["metadata"]["saved_to_db"], expected);
            assert_eq!(value["metadata"]["saved_count"], count);
        }
    }
}
