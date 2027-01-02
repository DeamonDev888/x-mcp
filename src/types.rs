//! Shared data structures. JSON field names match the TypeScript server.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A tweet as read from the page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TweetItem {
    pub id: String,
    pub title: String,
    pub content: String,
    pub url: String,
    /// ISO 8601, or `None` if the page did not show a machine-readable time.
    pub timestamp: Option<String>,
    pub author_handle: String,
    pub author_name: String,
    pub author_avatar: Option<String>,
    #[serde(default)]
    pub media: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XList {
    pub id: String,
    pub name: String,
    pub url: String,
    pub member_count: Option<u64>,
    pub mode: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BatchResult {
    pub added: Vec<String>,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NewsCategory {
    News,
    Calendar,
    EconomicData,
    Options,
    CentralBank,
    Employment,
    Tweet,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Sentiment {
    Bullish,
    Bearish,
    Neutral,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum MarketState {
    Trending,
    Ranging,
    Volatile,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreciseTimestamp {
    pub utc: String,
    pub unix_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_tz: Option<String>,
    /// True when the source gave no usable time and "now" was used.
    pub is_inferred: bool,
}

impl PreciseTimestamp {
    pub fn parse(input: Option<&str>) -> Self {
        match input.and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
            Some(date) => Self::from_date(date.with_timezone(&Utc), false),
            None => Self::from_date(Utc::now(), true),
        }
    }

    pub fn from_date(date: DateTime<Utc>, is_inferred: bool) -> Self {
        Self {
            utc: date.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            unix_ms: date.timestamp_millis(),
            original_tz: None,
            is_inferred,
        }
    }
}

pub type NewsVector8D = [f64; 8];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CorrelationMetadata {
    pub related_symbols: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fusion_event_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_level_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_at_news: Option<f64>,
    pub market_state: MarketState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fear_gauge: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vix_value: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnhancedNewsItem {
    pub id: String,
    pub title: String,
    pub source: String,
    pub url: String,
    pub content: String,
    pub category: NewsCategory,
    pub sentiment: Sentiment,
    pub timestamp: PreciseTimestamp,
    pub vector_8d: NewsVector8D,
    /// 1 low, 2 medium, 3 high, 4 critical.
    pub impact: i32,
    /// 1 official, 2 major news, 3 alternative.
    pub source_tier: i32,
    pub correlation: CorrelationMetadata,
    pub metadata: ItemMetadata,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemMetadata {
    #[serde(rename = "scraped_at")]
    pub scraped_at: String,
    pub version: String,
    pub author_handle: String,
    pub author_name: String,
    pub author_avatar: Option<String>,
    pub media_url: Option<String>,
}

/// An account as X's own API describes it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct XUser {
    pub username: String,
    pub name: String,
    pub url: String,
    pub bio: String,
    pub location: String,
    pub website: Option<String>,
    pub followers: Option<u64>,
    pub following: Option<u64>,
    pub posts: Option<u64>,
    pub followed_by_me: Option<bool>,
    pub follows_me: Option<bool>,
    pub muted: Option<bool>,
    pub blocked: Option<bool>,
}

/// A non-tweet notification from `/notifications` (likes, reposts, follows, quotes…).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NotificationItem {
    pub kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tweet_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tweet_url: Option<String>,
}

/// Engagement metrics of a single tweet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct TweetAnalytics {
    pub tweet_id: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_handle: Option<String>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub reposts: Option<u64>,
    pub replies: Option<u64>,
    pub quotes: Option<u64>,
    pub bookmarks: Option<u64>,
}

/// Summary of a DM conversation from `/messages`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct DmConversation {
    pub conversation_id: String,
    pub url: String,
    #[serde(default)]
    pub participants: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub unread: bool,
}
