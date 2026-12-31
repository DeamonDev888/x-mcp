//! PostgreSQL: market correlation lookups and `enhanced_news` persistence.
use crate::{config::DbConfig, types::*, vectors::VectorConfig};
use anyhow::{Context, Result, bail};
use chrono::DateTime;
use deadpool_postgres::{Client, Manager, ManagerConfig, Pool, RecyclingMethod, Runtime};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;
use tokio_postgres::{
    NoTls,
    types::{FromSqlOwned, ToSql},
};
use tracing::{debug, warn};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Covers a whole lookup: waiting for a connection, then the query.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// After a failed connection, calls fail at once for this long instead of each waiting for a timeout.
const RETRY_DELAY: Duration = Duration::from_secs(15);
const DEFAULT_SYMBOL: &str = "ES";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS enhanced_news (
        id SERIAL PRIMARY KEY,
        title TEXT NOT NULL,
        content TEXT,
        url TEXT UNIQUE,
        source VARCHAR(100),
        category VARCHAR(50),
        sentiment VARCHAR(20),
        impact_level INTEGER,
        source_tier INTEGER,
        vector_8d vector(8),
        published_at TIMESTAMPTZ,
        scraped_at TIMESTAMPTZ DEFAULT NOW(),
        metadata JSONB
    );
    CREATE INDEX IF NOT EXISTS idx_enhanced_news_vector
        ON enhanced_news USING ivfflat (vector_8d vector_l2_ops);";

const INSERT: &str = "
    INSERT INTO enhanced_news (title, content, url, source, category, sentiment, impact_level,
                               source_tier, vector_8d, published_at, metadata)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::text::vector, $10, $11)
    ON CONFLICT (url) DO NOTHING";

type Params<'a> = &'a [&'a (dyn ToSql + Sync)];

#[derive(Clone)]
pub struct Db {
    pool: Pool,
    ready: Arc<OnceCell<()>>,
    down_until: Arc<Mutex<Option<Instant>>>,
}

impl Db {
    /// Builds a lazy pool; does not connect.
    pub fn new(config: &DbConfig) -> Result<Self> {
        let mut pg = tokio_postgres::Config::new();
        pg.host(&config.host)
            .port(config.port)
            .dbname(&config.database)
            .user(&config.user)
            .password(&config.password)
            .application_name("x-mcp")
            .connect_timeout(CONNECT_TIMEOUT);
        let recycling = ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        };
        let pool = Pool::builder(Manager::from_config(pg, NoTls, recycling))
            .max_size(10)
            .create_timeout(Some(CONNECT_TIMEOUT))
            .runtime(Runtime::Tokio1)
            .build()?;
        Ok(Self {
            pool,
            ready: Arc::default(),
            down_until: Arc::default(),
        })
    }

    /// Creates `enhanced_news` if needed. Retried on each call until it succeeds once.
    pub async fn ensure_ready(&self) -> Result<()> {
        self.ready
            .get_or_try_init(|| async {
                let client = self.client().await?;
                client
                    .batch_execute(SCHEMA)
                    .await
                    .context("creating enhanced_news")
            })
            .await
            .copied()
    }

    /// Missing tables or rows give empty fields, never an error.
    pub async fn vector_config(&self) -> VectorConfig {
        let (current_vix, market_state, fear_gauge) = tokio::join!(
            self.last_price("VIX"),
            self.market_state(DEFAULT_SYMBOL),
            self.fear_gauge(DEFAULT_SYMBOL),
        );
        VectorConfig {
            current_vix,
            market_state,
            fear_gauge,
        }
    }

    pub async fn correlate(
        &self,
        at: &PreciseTimestamp,
        symbols: &[String],
    ) -> CorrelationMetadata {
        let primary = symbols.first().map_or(DEFAULT_SYMBOL, String::as_str);
        let price_and_levels = async {
            let price = self.last_price(primary).await;
            let levels = match price {
                Some(price) if price != 0.0 => self.market_levels(price, primary).await,
                _ => Vec::new(),
            };
            (price, levels)
        };
        let (fusion, (price, levels), market_state, fear_gauge, vix_value) = tokio::join!(
            self.fusion_events(at, primary),
            price_and_levels,
            self.market_state(primary),
            self.fear_gauge(primary),
            self.last_price("VIX"),
        );
        CorrelationMetadata {
            related_symbols: symbols.to_vec(),
            fusion_event_ids: (!fusion.is_empty()).then_some(fusion),
            related_level_ids: (!levels.is_empty()).then_some(levels),
            price_at_news: price,
            market_state,
            fear_gauge,
            vix_value,
        }
    }

    /// Returns the number of rows really inserted (duplicates by URL are not counted).
    pub async fn save(&self, items: &[EnhancedNewsItem]) -> Result<u64> {
        if items.is_empty() {
            return Ok(0);
        }
        self.ensure_ready().await?;
        let client = self.client().await?;
        let mut inserted = 0;
        let mut stored = 0;
        let mut failure = None;
        for item in items {
            match insert(&client, item).await {
                Ok(rows) => {
                    inserted += rows;
                    stored += 1;
                }
                Err(error) => {
                    warn!(url = %item.url, "tweet not saved: {error:#}");
                    failure = Some(error);
                    if client.is_closed() {
                        warn!("database connection lost, remaining tweets not saved");
                        break;
                    }
                }
            }
        }
        // Nothing went through: the caller must not take it for duplicates.
        match failure {
            Some(error) if stored == 0 => Err(error.context("aucun tweet enregistré")),
            _ => Ok(inserted),
        }
    }

    async fn client(&self) -> Result<Client> {
        if self
            .down_until
            .lock()
            .unwrap()
            .is_some_and(|until| Instant::now() < until)
        {
            bail!("database unreachable, next attempt in a few seconds");
        }
        let client = self.pool.get().await;
        *self.down_until.lock().unwrap() = client.is_err().then(|| Instant::now() + RETRY_DELAY);
        client.context("connecting to PostgreSQL")
    }

    async fn fusion_events(&self, at: &PreciseTimestamp, symbol: &str) -> Vec<String> {
        let Some(at) = DateTime::from_timestamp_millis(at.unix_ms) else {
            return Vec::new();
        };
        self.column(
            "SELECT id::text FROM fusion_events WHERE symbol = $1
             AND event_time BETWEEN $2::timestamptz - interval '30 minutes'
                                AND $2::timestamptz + interval '30 minutes'
             LIMIT 5",
            &[&symbol, &at],
        )
        .await
    }

    async fn market_levels(&self, price: f64, symbol: &str) -> Vec<String> {
        self.column(
            "SELECT id::text FROM market_levels WHERE symbol = $1
             AND price BETWEEN $2::float8::numeric * 0.995 AND $2::float8::numeric * 1.005
             LIMIT 5",
            &[&symbol, &price],
        )
        .await
    }

    async fn last_price(&self, symbol: &str) -> Option<f64> {
        self.number(
            "SELECT last_price::float8 FROM market_snapshots
             WHERE symbol = $1 ORDER BY snapshot_time DESC LIMIT 1",
            symbol,
        )
        .await
    }

    async fn fear_gauge(&self, symbol: &str) -> Option<f64> {
        self.number(
            "SELECT fear_gauge::float8 FROM semantic_context
             WHERE symbol = $1 ORDER BY recorded_at DESC LIMIT 1",
            symbol,
        )
        .await
    }

    async fn market_state(&self, symbol: &str) -> MarketState {
        let state: Vec<String> = self
            .column(
                "SELECT market_state::text FROM semantic_context
                 WHERE symbol = $1 ORDER BY recorded_at DESC LIMIT 1",
                &[&symbol],
            )
            .await;
        match state.first().map(|state| state.to_uppercase()).as_deref() {
            Some("TRENDING") => MarketState::Trending,
            Some("RANGING") => MarketState::Ranging,
            Some("VOLATILE") => MarketState::Volatile,
            _ => MarketState::Unknown,
        }
    }

    async fn number(&self, sql: &str, symbol: &str) -> Option<f64> {
        let values: Vec<f64> = self.column(sql, &[&symbol]).await;
        values.first().copied().filter(|value| value.is_finite())
    }

    /// Non-null values of the first column; empty on any error.
    async fn column<T: FromSqlOwned>(&self, sql: &str, params: Params<'_>) -> Vec<T> {
        let query = async {
            let client = self.client().await?;
            let statement = client.prepare_cached(sql).await?;
            let rows = client.query(&statement, params).await?;
            let values: Result<Vec<Option<T>>, _> = rows.iter().map(|row| row.try_get(0)).collect();
            Ok::<_, anyhow::Error>(values?.into_iter().flatten().collect())
        };
        let result = tokio::time::timeout(LOOKUP_TIMEOUT, query).await;
        result
            .unwrap_or_else(|_| bail!("timed out"))
            .unwrap_or_else(|error| {
                debug!("correlation lookup skipped: {error:#}");
                Vec::new()
            })
    }
}

async fn insert(client: &Client, item: &EnhancedNewsItem) -> Result<u64> {
    let statement = client.prepare_cached(INSERT).await?;
    let rows = client
        .execute(
            &statement,
            &[
                &item.title,
                &item.content,
                &item.url,
                &item.source,
                &label(&item.category)?,
                &label(&item.sentiment)?,
                &item.impact,
                &item.source_tier,
                &format_vector(&item.vector_8d),
                &DateTime::from_timestamp_millis(item.timestamp.unix_ms),
                &serde_json::to_value(&item.correlation)?,
            ],
        )
        .await?;
    Ok(rows)
}

/// The JSON name of a unit enum variant.
fn label(value: &impl serde::Serialize) -> Result<String> {
    Ok(serde_json::from_value(serde_json::to_value(value)?)?)
}

/// pgvector stores 32-bit floats and can reject tiny 64-bit ones, such as the recency of an old tweet.
fn format_vector(vector: &NewsVector8D) -> String {
    let values: Vec<String> = vector
        .iter()
        .map(|value| (*value as f32).to_string())
        .collect();
    format!("[{}]", values.join(","))
}
