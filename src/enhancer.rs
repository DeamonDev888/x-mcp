//! Turns a raw tweet into an `EnhancedNewsItem`: symbols, sentiment, French translation, vector.
use crate::{
    db::Db,
    types::*,
    vectors::{VectorConfig, VectorInput, count_keywords, generate_vector_8d},
};
use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use regex::Regex;
use std::{sync::LazyLock, time::Duration};
use tokio::time::{Instant, timeout_at};
use tracing::debug;

const TRANSLATE_URL: &str = "https://translate.googleapis.com/translate_a/single";
const TRANSLATE_TIMEOUT: Duration = Duration::from_secs(5);
const TRANSLATE_MAX_CHARS: usize = 1000;

/// Trading jargon restored after translation. Order matters: "marché de l'ours" before "ours".
const GLOSSARY: &[(&str, &str)] = &[
    ("marché du taureau", "Bull Market"),
    ("marché de l'ours", "Bear Market"),
    ("presse à imprimer", "Money Printer"),
    ("taureaux", "Bulls"),
    ("ours", "Bears"),
    ("compression courte", "Short Squeeze"),
    ("taux d'intérêt", "Taux"),
    ("réserve fédérale", "FED"),
    ("rendement", "Yield"),
    ("objectif de cours", "Target"),
    ("actions", "Actions"),
    ("résultats", "Earnings"),
    ("faucon", "Hawkish"),
    ("colombe", "Dovish"),
    ("contrats à terme", "Futures"),
    ("marchés", "Marchés"),
    ("augmentation", "Pump"),
    ("diminution", "Dump"),
    ("effondrement", "Crash"),
    ("liquidation", "Liquidation"),
    ("confiance", "Sentiment"),
    ("clôture", "Close"),
    ("overnight", "Overnight"),
    ("spread", "Spread"),
];

const BULLISH: &[&str] = &[
    "buy", "long", "rally", "surge", "bullish", "up", "higher", "moon", "pumping", "🚀", "📈",
    "gem", "breakout",
];
const BEARISH: &[&str] = &[
    "sell",
    "short",
    "crash",
    "drop",
    "bearish",
    "down",
    "lower",
    "dump",
    "dumping",
    "📉",
    "fud",
    "breakdown",
];

#[derive(Clone)]
pub struct Enhancer {
    translator: Option<Translator>,
}

#[derive(Clone)]
struct Translator {
    http: reqwest::Client,
    url: String,
}

impl Enhancer {
    pub fn new(translate: bool) -> Self {
        Self {
            translator: translate.then(|| Translator::new(TRANSLATE_URL)),
        }
    }

    /// Translates through another endpoint speaking the same protocol, such as a test server.
    pub fn with_translate_url(url: &str) -> Self {
        Self {
            translator: Some(Translator::new(url)),
        }
    }

    /// Symbols, sentiment and vector come from the original text, before translation.
    pub async fn enhance(
        &self,
        tweet: TweetItem,
        config: &VectorConfig,
        db: Option<&Db>,
    ) -> EnhancedNewsItem {
        const IMPACT_MEDIUM: i32 = 2;
        const TIER_ALTERNATIVE: i32 = 3;

        let timestamp = PreciseTimestamp::parse(tweet.timestamp.as_deref());
        let sentiment = analyze_sentiment(&tweet.content);
        let symbols = extract_symbols(&tweet.content);
        let vector_8d = generate_vector_8d(
            &VectorInput {
                title: &tweet.title,
                content: &tweet.content,
                category: NewsCategory::Tweet,
                sentiment,
                impact: IMPACT_MEDIUM,
                source_tier: TIER_ALTERNATIVE,
                timestamp: &timestamp,
            },
            config,
        );
        let correlate = async {
            match db {
                Some(db) => db.correlate(&timestamp, &symbols).await,
                None => CorrelationMetadata {
                    related_symbols: symbols.clone(),
                    ..Default::default()
                },
            }
        };
        let (title, content, correlation) = tokio::join!(
            self.translate(&tweet.title),
            self.translate(&tweet.content),
            correlate,
        );

        EnhancedNewsItem {
            id: tweet.id,
            title,
            source: format!("X (@{})", tweet.author_handle),
            url: tweet.url,
            content,
            category: NewsCategory::Tweet,
            sentiment,
            timestamp,
            vector_8d,
            impact: IMPACT_MEDIUM,
            source_tier: TIER_ALTERNATIVE,
            correlation,
            metadata: ItemMetadata {
                scraped_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                version: "3.0.0".into(),
                author_handle: tweet.author_handle,
                author_name: tweet.author_name,
                author_avatar: tweet.author_avatar,
                media_url: tweet.media.into_iter().next(),
            },
        }
    }

    /// Like `enhance`, but after `until` the tweet comes back without translation or database
    /// lookups: both are optional and must not fail a read.
    pub async fn enhance_by(
        &self,
        tweet: TweetItem,
        config: &VectorConfig,
        db: Option<&Db>,
        until: Instant,
    ) -> EnhancedNewsItem {
        match timeout_at(until, self.enhance(tweet.clone(), config, db)).await {
            Ok(item) => item,
            Err(_) => Self::new(false).enhance(tweet, config, None).await,
        }
    }

    /// Returns the original text when translation is off, pointless, failing, or would cut it.
    async fn translate(&self, text: &str) -> String {
        match &self.translator {
            Some(translator) if (5..=TRANSLATE_MAX_CHARS).contains(&text.chars().count()) => {
                translator.to_french(text).await.unwrap_or_else(|error| {
                    debug!("translation skipped: {:#}", error);
                    text.to_owned()
                })
            }
            _ => text.to_owned(),
        }
    }
}

impl Translator {
    fn new(url: &str) -> Self {
        Self {
            http: reqwest::Client::new(),
            url: url.to_owned(),
        }
    }

    async fn to_french(&self, text: &str) -> Result<String> {
        static LINE_BREAKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\n\r]+").unwrap());
        let query = LINE_BREAKS.replace_all(text, " ");
        let request = self
            .http
            .get(&self.url)
            .query(&[
                ("client", "gtx"),
                ("sl", "auto"),
                ("tl", "fr"),
                ("dt", "t"),
                ("q", &query),
            ])
            .timeout(TRANSLATE_TIMEOUT);
        // `without_url`: the URL holds the whole tweet.
        let body: serde_json::Value =
            async { request.send().await?.error_for_status()?.json().await }
                .await
                .map_err(reqwest::Error::without_url)?;

        // [[["translated sentence", "original sentence", ...], ...], ...]
        let sentences = body[0].as_array().context("unexpected response")?;
        let translated: String = sentences.iter().filter_map(|s| s[0].as_str()).collect();
        anyhow::ensure!(!translated.is_empty(), "empty translation");
        Ok(refine_financial_terms(&translated))
    }
}

/// Replaces whole words from the glossary, ignoring case.
pub fn refine_financial_terms(text: &str) -> String {
    static TERMS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        let compile = |term| Regex::new(&format!("(?i){term}")).unwrap();
        GLOSSARY
            .iter()
            .map(|&(term, jargon)| (compile(term), jargon))
            .collect()
    });
    // Not `\b`: the original counts only these characters as part of a word.
    let in_word = |c: Option<char>| {
        c.is_some_and(|c| c.is_ascii_alphanumeric() || ('\u{c0}'..='\u{ff}').contains(&c))
    };
    TERMS.iter().fold(text.to_owned(), |text, (term, jargon)| {
        let replaced = term.replace_all(&text, |captures: &regex::Captures| {
            let found = captures.get(0).unwrap();
            let before = text[..found.start()].chars().next_back();
            let after = text[found.end()..].chars().next();
            if in_word(before) || in_word(after) {
                found.as_str()
            } else {
                jargon
            }
            .to_owned()
        });
        replaced.into_owned()
    })
}

/// Tickers from `$BTC`, known `#hashtags`, or else a few keywords; unique, in order of appearance.
pub fn extract_symbols(content: &str) -> Vec<String> {
    static TICKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$([A-Za-z]{2,6})").unwrap());
    static HASHTAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#([A-Za-z0-9]+)").unwrap());

    let mut symbols: Vec<String> = Vec::new();
    let mut add = |symbol: &str| {
        if !symbols.iter().any(|known| known == symbol) {
            symbols.push(symbol.to_owned());
        }
    };
    for captures in TICKER.captures_iter(content) {
        add(&captures[1].to_uppercase());
    }
    for captures in HASHTAG.captures_iter(content) {
        match captures[1].to_uppercase().as_str() {
            "BITCOIN" | "BTC" => add("BTC"),
            "ETHEREUM" | "ETH" => add("ETH"),
            "SOLANA" => add("SOL"),
            "SP500" | "SPX" | "SPY" => add("ES"),
            "NASDAQ" | "QQQ" => add("NQ"),
            "GOLD" => add("GC"),
            "OIL" => add("CL"),
            _ => {}
        }
    }
    if symbols.is_empty() {
        let upper = content.to_uppercase();
        let keywords = [
            ("BITCOIN", "BTC"),
            ("ETHEREUM", "ETH"),
            ("SP500", "ES"),
            ("S&P 500", "ES"),
        ];
        for (keyword, symbol) in keywords {
            if upper.contains(keyword) && !symbols.iter().any(|known| known == symbol) {
                symbols.push(symbol.to_owned());
            }
        }
    }
    symbols
}

pub fn analyze_sentiment(text: &str) -> Sentiment {
    let text = text.to_lowercase();
    match count_keywords(&text, BULLISH).cmp(&count_keywords(&text, BEARISH)) {
        std::cmp::Ordering::Greater => Sentiment::Bullish,
        std::cmp::Ordering::Less => Sentiment::Bearish,
        std::cmp::Ordering::Equal => Sentiment::Neutral,
    }
}
