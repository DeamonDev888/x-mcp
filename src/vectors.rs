//! 8-dimensional vectors stored in pgvector.
//!
//! Keywords match as substrings ("up" in "support"): crude, but stored vectors depend on it.
use crate::types::*;
use chrono::Utc;

const BULLISH: &[&str] = &[
    "rally",
    "surge",
    "soar",
    "jump",
    "gain",
    "rise",
    "climb",
    "up",
    "higher",
    "bull",
    "bullish",
    "positive",
    "growth",
    "expansion",
    "recovery",
    "boom",
    "optimism",
    "confident",
    "strong",
    "robust",
    "beat",
    "exceed",
    "outperform",
    "upgrade",
    "buy",
    "long",
    "breakout",
    "support",
    "momentum",
];
const BEARISH: &[&str] = &[
    "crash",
    "plunge",
    "tumble",
    "drop",
    "fall",
    "decline",
    "sink",
    "down",
    "lower",
    "bear",
    "bearish",
    "negative",
    "recession",
    "contraction",
    "slowdown",
    "bust",
    "pessimism",
    "fear",
    "weak",
    "fragile",
    "miss",
    "disappoint",
    "underperform",
    "downgrade",
    "sell",
    "short",
    "breakdown",
    "resistance",
    "correction",
    "pullback",
];
const HIGH_IMPACT: &[&str] = &[
    "fed",
    "fomc",
    "powell",
    "interest rate",
    "rate decision",
    "rate hike",
    "rate cut",
    "inflation",
    "cpi",
    "ppi",
    "gdp",
    "employment",
    "unemployment",
    "payroll",
    "nfp",
    "emergency",
    "crisis",
    "war",
    "tariff",
    "sanction",
    "default",
    "bailout",
    "crash",
    "circuit breaker",
    "halt",
    "volatility",
    "vix",
    "black swan",
];
const URGENCY: &[&str] = &[
    "breaking",
    "just in",
    "urgent",
    "alert",
    "flash",
    "now",
    "immediate",
    "developing",
    "live",
    "real-time",
    "update",
    "latest",
];
const VOLATILITY: &[&str] = &[
    "vix",
    "volatility",
    "options",
    "put",
    "call",
    "hedge",
    "protection",
    "insurance",
    "gamma",
    "squeeze",
    "skew",
    "implied",
    "realized",
];

const RECENCY_HALF_LIFE_HOURS: f64 = 6.0;

#[derive(Debug, Clone, Default)]
pub struct VectorConfig {
    pub current_vix: Option<f64>,
    pub market_state: MarketState,
    pub fear_gauge: Option<f64>,
}

pub struct VectorInput<'a> {
    pub title: &'a str,
    pub content: &'a str,
    pub category: NewsCategory,
    pub sentiment: Sentiment,
    pub impact: i32,
    pub source_tier: i32,
    pub timestamp: &'a PreciseTimestamp,
}

/// Sentiment, impact, urgency, reliability, volatility, trend alignment, category, recency.
pub fn generate_vector_8d(input: &VectorInput<'_>, config: &VectorConfig) -> NewsVector8D {
    let text = format!("{} {}", input.title, input.content).to_lowercase();
    let recency = recency_decay(input.timestamp);
    [
        sentiment_score(&text),
        impact_score(&text, input.category, input.impact),
        (keyword_score(&text, URGENCY, 0.15) + recency * 0.3).min(1.0),
        match input.source_tier {
            1 => 1.0,
            2 => 0.75,
            _ => 0.5,
        },
        volatility_signal(&text, config.current_vix),
        trend_alignment(input.sentiment, config.market_state),
        category_weight(input.category),
        recency,
    ]
}

/// Number of `keywords` present in `text`, which must be lowercase.
pub(crate) fn count_keywords(text: &str, keywords: &[&str]) -> usize {
    keywords
        .iter()
        .filter(|keyword| text.contains(**keyword))
        .count()
}

/// Repeated addition rather than a product, to round exactly like the TypeScript version.
fn keyword_score(text: &str, keywords: &[&str], weight: f64) -> f64 {
    (0..count_keywords(text, keywords)).fold(0.0, |score, _| score + weight)
}

fn sentiment_score(text: &str) -> f64 {
    let bullish = count_keywords(text, BULLISH) as f64;
    let bearish = count_keywords(text, BEARISH) as f64;
    let total = bullish + bearish;
    if total == 0.0 {
        0.0
    } else {
        (bullish - bearish) / total
    }
}

fn impact_score(text: &str, category: NewsCategory, impact: i32) -> f64 {
    let boost = match category {
        NewsCategory::CentralBank => 0.2,
        NewsCategory::EconomicData => 0.15,
        NewsCategory::Options => 0.1,
        _ => 0.0,
    };
    (f64::from(impact) / 4.0 + keyword_score(text, HIGH_IMPACT, 0.1) + boost).min(1.0)
}

/// A VIX of 10 or less adds nothing, 40 or more adds 0.5.
fn volatility_signal(text: &str, vix: Option<f64>) -> f64 {
    let vix_score = vix.map_or(0.0, |vix| ((vix - 10.0) / 30.0).clamp(0.0, 1.0));
    (keyword_score(text, VOLATILITY, 0.1) + vix_score * 0.5).min(1.0)
}

fn trend_alignment(sentiment: Sentiment, state: MarketState) -> f64 {
    let score = match sentiment {
        Sentiment::Bullish => 1.0,
        Sentiment::Bearish => -1.0,
        Sentiment::Neutral | Sentiment::Unknown => return 0.0,
    };
    score
        * match state {
            MarketState::Trending => 1.0,
            MarketState::Volatile | MarketState::Ranging => 0.5,
            MarketState::Unknown => 0.75,
        }
}

fn category_weight(category: NewsCategory) -> f64 {
    match category {
        NewsCategory::CentralBank => 1.0,
        NewsCategory::EconomicData => 0.9,
        NewsCategory::Employment => 0.8,
        NewsCategory::Options => 0.7,
        NewsCategory::Calendar => 0.6,
        NewsCategory::News => 0.5,
        NewsCategory::Tweet => 0.4,
    }
}

fn recency_decay(timestamp: &PreciseTimestamp) -> f64 {
    let age_hours = (Utc::now().timestamp_millis() - timestamp.unix_ms) as f64 / 3_600_000.0;
    (-std::f64::consts::LN_2 * age_hours / RECENCY_HALF_LIFE_HOURS).exp()
}
