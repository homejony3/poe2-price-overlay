use crate::item::Rarity;
use crate::ninja::NinjaPrices;
use crate::parser::strip_markup;
use crate::ratelimit::{RateLimitStatus, RateLimiter, RateLimiterSnapshot};
use crate::stats::DEFAULT_USER_AGENT;
use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use thiserror::Error;

const TRADE_BASE: &str = "https://www.pathofexile.com/api/trade2";
const LEAGUES_URL: &str = "https://www.pathofexile.com/api/trade2/data/leagues";
const CACHE_TTL: Duration = Duration::from_secs(300);
pub const CACHE_TTL_LONG: Duration = Duration::from_secs(45 * 60);
const MAX_SEARCH_CACHE: usize = 128;
const MAX_LISTING_CACHE: usize = 1024;
const MAX_PERSIST_SEARCHES: usize = 64;
const MAX_PERSIST_LISTINGS: usize = 300;
const SOFT_PACE_MAX: Duration = Duration::from_secs(10);
const LEAGUES_CACHE_TTL: Duration = Duration::from_secs(6 * 3600);

static RE_STAT_NUM: Lazy<Regex> = Lazy::new(|| Regex::new(r"([+-]?\d+(?:\.\d+)?)").unwrap());

#[derive(Debug, Error)]
pub enum TradeError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Trade API returned {status}: {body}")]
    Api { status: u16, body: String },
    #[error("Rate limited by Trade API (retry after {0}s)")]
    RateLimited(u64),
    #[error("Invalid JSON response: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub id: String,
    pub total: usize,
    pub ids: Vec<String>,
    #[serde(default)]
    pub inexact: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemSummary {
    pub name: String,
    pub type_line: String,
    pub ilvl: Option<u32>,
    pub mods: Vec<String>,
    #[serde(default)]
    pub corrupted: bool,
    #[serde(default = "default_rare")]
    pub rarity: Rarity,
    #[serde(default)]
    pub dps: Option<f64>,
    #[serde(default)]
    pub pdps: Option<f64>,
    #[serde(default)]
    pub edps: Option<f64>,
    #[serde(default)]
    pub ar: Option<f64>,
    #[serde(default)]
    pub ev: Option<f64>,
    #[serde(default)]
    pub es: Option<f64>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub quality: Option<u32>,
    #[serde(default)]
    pub sockets: u32,
    #[serde(default)]
    pub socketed_items: Vec<String>,
    #[serde(default)]
    pub implicit_mods: Vec<String>,
    #[serde(default)]
    pub rune_mods: Vec<String>,
    #[serde(default)]
    pub fractured_mods: Vec<String>,
    #[serde(default)]
    pub enchant_mods: Vec<String>,
    #[serde(default)]
    pub explicit_mods: Vec<String>,
    #[serde(default)]
    pub fractured_tiers: Vec<Option<String>>,
    #[serde(default)]
    pub explicit_tiers: Vec<Option<String>>,
}

fn default_rare() -> Rarity {
    Rarity::Rare
}

fn default_one_f32() -> f32 {
    1.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BuyoutKind {
    #[default]
    InstantBuyout,
    WhisperBuyout,
    DumpTab,
}

impl BuyoutKind {
    pub fn label(self) -> &'static str {
        match self {
            BuyoutKind::InstantBuyout => "Buyout",
            BuyoutKind::WhisperBuyout => "Whisper",
            BuyoutKind::DumpTab => "Tab",
        }
    }

    pub fn weight(self) -> f64 {
        match self {
            BuyoutKind::InstantBuyout => 1.0,
            BuyoutKind::WhisperBuyout => 0.7,
            BuyoutKind::DumpTab => 0.4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SellerStatus {
    #[default]
    Unknown,
    Online,
    Afk,
    Offline,
}

impl SellerStatus {
    pub fn label(self) -> &'static str {
        match self {
            SellerStatus::Online => "Online",
            SellerStatus::Afk => "AFK",
            SellerStatus::Offline => "Offline",
            SellerStatus::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listing {
    #[serde(default)]
    pub listing_id: String,
    pub price_amount: f64,
    pub currency: String,
    pub price_ex: Option<f64>,
    #[serde(default)]
    pub socketable_value_ex: f64,
    #[serde(default)]
    pub adjusted_price_ex: Option<f64>,
    pub indexed: Option<DateTime<Utc>>,
    pub account: String,
    #[serde(default)]
    pub seller_status: SellerStatus,
    pub item_summary: ItemSummary,
    pub stat_ids: Vec<String>,
    #[serde(default)]
    pub stat_values: Vec<(String, f64)>,
    #[serde(default)]
    pub buyout_kind: BuyoutKind,
    #[serde(default = "default_one_f32")]
    pub similarity_score: f32,
    #[serde(default)]
    pub diff_summary: Option<String>,
}

#[derive(Debug, Clone)]
struct SearchCacheEntry {
    expires_at: Instant,
    search: SearchResult,
}

#[derive(Debug, Clone)]
struct ListingCacheEntry {
    expires_at: Instant,
    listing: Listing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedTradeCache {
    searches: Vec<(String, u64, SearchResult)>,
    listings: Vec<(String, u64, Listing)>,
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedRateLimits {
    search: RateLimiterSnapshot,
    fetch: RateLimiterSnapshot,
}

pub struct TradeClient {
    http: reqwest::Client,
    pub search_limiter: Arc<RateLimiter>,
    pub fetch_limiter: Arc<RateLimiter>,
    search_cache: Mutex<HashMap<String, SearchCacheEntry>>,
    listing_cache: Mutex<HashMap<String, ListingCacheEntry>>,
    state_path: Option<PathBuf>,
    cache_path: Option<PathBuf>,
    poesessid: RwLock<Option<String>>,
}

impl TradeClient {
    pub fn new() -> Result<Self, TradeError> {
        Self::with_options(None, None)
    }

    /// Creates a `TradeClient` that persists rate-limit state under `cache_dir/ratelimit_state.json`,
    /// persists search/listing cache under `cache_dir/trade_cache.json`,
    /// and optionally sends `Cookie: POESESSID=...` for higher account-scoped rate limits.
    pub fn with_options(
        cache_dir: Option<PathBuf>,
        poesessid: Option<String>,
    ) -> Result<Self, TradeError> {
        let http = reqwest::Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .gzip(true)
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .timeout(Duration::from_secs(20))
            .build()?;
        let search_limiter = Arc::new(RateLimiter::search_default());
        let fetch_limiter = Arc::new(RateLimiter::fetch_default());
        let state_path = cache_dir.as_ref().map(|d| d.join("ratelimit_state.json"));
        let cache_path = cache_dir.as_ref().map(|d| d.join("trade_cache.json"));
        if let Some(ref p) = state_path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(saved) = serde_json::from_str::<PersistedRateLimits>(&raw) {
                    search_limiter.import_snapshot(&saved.search);
                    fetch_limiter.import_snapshot(&saved.fetch);
                }
            }
        }
        let mut init_searches = HashMap::new();
        let mut init_listings = HashMap::new();
        if let Some(ref p) = cache_path {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(saved) = serde_json::from_str::<PersistedTradeCache>(&raw) {
                    let now = Instant::now();
                    let unix_ms = now_unix_ms();
                    for (k, exp_ms, sr) in saved.searches {
                        if exp_ms > unix_ms {
                            init_searches.insert(
                                k,
                                SearchCacheEntry {
                                    expires_at: now + Duration::from_millis(exp_ms - unix_ms),
                                    search: sr,
                                },
                            );
                        }
                    }
                    for (k, exp_ms, lst) in saved.listings {
                        if exp_ms > unix_ms {
                            init_listings.insert(
                                k,
                                ListingCacheEntry {
                                    expires_at: now + Duration::from_millis(exp_ms - unix_ms),
                                    listing: lst,
                                },
                            );
                        }
                    }
                }
            }
        }
        let sid = poesessid
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Ok(Self {
            http,
            search_limiter,
            fetch_limiter,
            search_cache: Mutex::new(init_searches),
            listing_cache: Mutex::new(init_listings),
            state_path,
            cache_path,
            poesessid: RwLock::new(sid),
        })
    }

    fn persist_trade_cache(&self) {
        let Some(ref path) = self.cache_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let now = Instant::now();
        let unix_ms = now_unix_ms();
        let min_rem = Duration::from_secs(30);

        let mut searches: Vec<(String, u64, SearchResult)> = {
            let c = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
            c.iter()
                .filter_map(|(k, v)| {
                    let rem = v.expires_at.checked_duration_since(now)?;
                    (rem > min_rem).then(|| (k.clone(), unix_ms + rem.as_millis() as u64, v.search.clone()))
                })
                .collect()
        };
        searches.sort_by(|a, b| b.1.cmp(&a.1));
        searches.truncate(MAX_PERSIST_SEARCHES);

        let mut listings: Vec<(String, u64, Listing)> = {
            let c = self.listing_cache.lock().unwrap_or_else(|e| e.into_inner());
            c.iter()
                .filter_map(|(k, v)| {
                    let rem = v.expires_at.checked_duration_since(now)?;
                    (rem > min_rem).then(|| (k.clone(), unix_ms + rem.as_millis() as u64, v.listing.clone()))
                })
                .collect()
        };
        listings.sort_by(|a, b| b.1.cmp(&a.1));
        listings.truncate(MAX_PERSIST_LISTINGS);

        let payload = PersistedTradeCache { searches, listings };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn set_poesessid(&self, sid: Option<String>) {
        let cleaned = sid
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        *self.poesessid.write().unwrap_or_else(|e| e.into_inner()) = cleaned;
    }

    pub fn has_poesessid(&self) -> bool {
        self.poesessid
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn current_cookie(&self) -> Option<String> {
        self.poesessid
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| format!("POESESSID={}", s))
    }

    fn apply_auth_cookie(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(cookie) = self.current_cookie() {
            req.header(reqwest::header::COOKIE, cookie)
        } else {
            req
        }
    }

    fn persist_rate_limits(&self) {
        let Some(ref path) = self.state_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let payload = PersistedRateLimits {
            search: self.search_limiter.export_snapshot(),
            fetch: self.fetch_limiter.export_snapshot(),
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn rate_limit_debug_summary(&self) -> (String, String) {
        (
            self.search_limiter.debug_rules_summary(),
            self.fetch_limiter.debug_rules_summary(),
        )
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Inserts a `SearchResult` into the in-memory query cache with the default 5m TTL.
    pub fn cache_search_result(&self, league: &str, query_json: &Value, search: SearchResult) {
        self.cache_search_result_with_ttl(league, query_json, search, CACHE_TTL);
    }

    /// Inserts a `SearchResult` into the query cache with a custom TTL and persists to disk.
    pub fn cache_search_result_with_ttl(
        &self,
        league: &str,
        query_json: &Value,
        search: SearchResult,
        ttl: Duration,
    ) {
        let key = format!("{}::{}", league, query_json);
        let now = Instant::now();
        {
            let mut cache = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, v| v.expires_at > now);
            if cache.len() >= MAX_SEARCH_CACHE {
                if let Some(oldest_key) = cache
                    .iter()
                    .min_by_key(|(_, v)| v.expires_at)
                    .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest_key);
                }
            }
            cache.insert(
                key,
                SearchCacheEntry {
                    expires_at: now + ttl,
                    search,
                },
            );
        }
        self.persist_trade_cache();
    }

    /// Looks up a fresh cached `SearchResult` for `(league, query_json)`.
    pub fn get_cached_search(&self, league: &str, query_json: &Value) -> Option<SearchResult> {
        let key = format!("{}::{}", league, query_json);
        let now = Instant::now();
        let cache = self.search_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(&key)
            .filter(|e| e.expires_at > now)
            .map(|e| e.search.clone())
    }

    /// Inserts listings into the per-`listing_id` cache with the default 5m TTL.
    pub fn cache_listings(&self, listings: &[Listing]) {
        self.cache_listings_with_ttl(listings, CACHE_TTL);
    }

    /// Inserts listings into the per-`listing_id` cache with a custom TTL and persists to disk.
    pub fn cache_listings_with_ttl(&self, listings: &[Listing], ttl: Duration) {
        if listings.is_empty() {
            return;
        }
        let now = Instant::now();
        {
            let mut cache = self.listing_cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, v| v.expires_at > now);
            for l in listings {
                if l.listing_id.is_empty() {
                    continue;
                }
                if cache.len() >= MAX_LISTING_CACHE && !cache.contains_key(&l.listing_id) {
                    if let Some(oldest_key) = cache
                        .iter()
                        .min_by_key(|(_, v)| v.expires_at)
                        .map(|(k, _)| k.clone())
                    {
                        cache.remove(&oldest_key);
                    }
                }
                cache.insert(
                    l.listing_id.clone(),
                    ListingCacheEntry {
                        expires_at: now + ttl,
                        listing: l.clone(),
                    },
                );
            }
        }
        self.persist_trade_cache();
    }

    /// Looks up a fresh cached `Listing` by `listing_id`.
    pub fn get_cached_listing(&self, listing_id: &str) -> Option<Listing> {
        let now = Instant::now();
        let cache = self.listing_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .get(listing_id)
            .filter(|e| e.expires_at > now)
            .map(|e| e.listing.clone())
    }

    /// Protected GET for GGG static trade2 data endpoints (`/api/trade2/data/*`).
    /// Respects active 429 locks, attaches `POESESSID`, and propagates any 429 Retry-After to both limiters.
    pub async fn fetch_static_json(&self, url: &str) -> Result<String, TradeError> {
        for status in [self.search_limiter.status(), self.fetch_limiter.status()] {
            if let RateLimitStatus::RateLimited { retry_after_secs } = status {
                return Err(TradeError::RateLimited(retry_after_secs));
            }
        }
        let resp = self.apply_auth_cookie(self.http.get(url)).send().await?;
        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after = header_str(&resp, "retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60);
            self.search_limiter.mark_rate_limited(retry_after);
            self.fetch_limiter.mark_rate_limited(retry_after);
            self.persist_rate_limits();
            return Err(TradeError::RateLimited(retry_after));
        }
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(TradeError::Api {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(text)
    }

    /// Maximum wait currently enforced by either the search or fetch limiter.
    pub fn current_rate_limit_wait(&self) -> Option<Duration> {
        match (
            self.search_limiter.current_wait(),
            self.fetch_limiter.current_wait(),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub fn rate_limit_status(&self) -> (RateLimitStatus, RateLimitStatus) {
        (self.search_limiter.status(), self.fetch_limiter.status())
    }

    pub fn search_spare_tokens(&self) -> usize {
        self.search_limiter.spare_tokens()
    }

    pub fn fetch_spare_tokens(&self) -> usize {
        self.fetch_limiter.spare_tokens()
    }

    pub fn trade_url(league: &str, search_id: &str) -> String {
        format!(
            "https://www.pathofexile.com/trade2/search/poe2/{}/{}",
            urlencoding::encode(league),
            urlencoding::encode(search_id)
        )
    }

    pub fn trade_query_url(league: &str, query_json: &Value) -> String {
        let q = serde_json::to_string(query_json).unwrap_or_default();
        format!(
            "https://www.pathofexile.com/trade2/search/poe2/{}?q={}",
            urlencoding::encode(league),
            urlencoding::encode(&q)
        )
    }

    pub async fn fetch_leagues(&self) -> Result<Vec<String>, TradeError> {
        for status in [self.search_limiter.status(), self.fetch_limiter.status()] {
            if let RateLimitStatus::RateLimited { retry_after_secs } = status {
                return Err(TradeError::RateLimited(retry_after_secs));
            }
        }
        let resp = self
            .apply_auth_cookie(self.http.get(LEAGUES_URL))
            .send()
            .await?;
        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after = header_str(&resp, "retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60);
            self.search_limiter.mark_rate_limited(retry_after);
            self.fetch_limiter.mark_rate_limited(retry_after);
            self.persist_rate_limits();
            return Err(TradeError::RateLimited(retry_after));
        }
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(TradeError::Api {
                status: status.as_u16(),
                body: text,
            });
        }
        let v: Value = serde_json::from_str(&text)?;
        let mut out = Vec::new();
        if let Some(arr) = v.get("result").and_then(|r| r.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|x| x.as_str()) {
                    out.push(id.to_string());
                }
            }
        }
        Ok(out)
    }

    /// Returns cached league IDs if `leagues.json` is under 6 hours old; otherwise fetches and caches.
    pub async fn fetch_leagues_cached(
        &self,
        cache_dir: &std::path::Path,
    ) -> Result<Vec<String>, TradeError> {
        let path = cache_dir.join("leagues.json");
        let cached = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
            .filter(|v| !v.is_empty());
        let fresh = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < LEAGUES_CACHE_TTL);

        if fresh {
            if let Some(v) = cached {
                return Ok(v);
            }
        }

        match self.fetch_leagues().await {
            Ok(v) => {
                if !v.is_empty() {
                    let _ = std::fs::create_dir_all(cache_dir);
                    if let Ok(json) = serde_json::to_string(&v) {
                        let _ = std::fs::write(&path, json);
                    }
                }
                Ok(v)
            }
            Err(err) => {
                if let Some(v) = cached {
                    Ok(v)
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Runs a trade2 search with a two-layer persistent cache (default 5m TTL).
    pub async fn search_and_fetch(
        &self,
        league: &str,
        query_json: &Value,
        max_listings: usize,
        ninja: &NinjaPrices,
    ) -> Result<(SearchResult, Vec<Listing>), TradeError> {
        self.search_and_fetch_with_ttl(league, query_json, max_listings, ninja, CACHE_TTL)
            .await
    }

    /// Runs a trade2 search with a two-layer persistent cache and custom TTL
    /// (e.g. 45m for crafting bases / uniques, 5m for rares).
    pub async fn search_and_fetch_with_ttl(
        &self,
        league: &str,
        query_json: &Value,
        max_listings: usize,
        ninja: &NinjaPrices,
        ttl: Duration,
    ) -> Result<(SearchResult, Vec<Listing>), TradeError> {
        let search = if let Some(hit) = self.get_cached_search(league, query_json) {
            hit
        } else {
            // Pre-flight combined check: never burn a /search token if /fetch is blocked or stalled.
            match self.fetch_limiter.estimate_wait(1) {
                Err(secs) => return Err(TradeError::RateLimited(secs)),
                Ok(w) if w > SOFT_PACE_MAX => {
                    return Err(TradeError::RateLimited(w.as_secs().max(1)));
                }
                Ok(_) => {}
            }
            let s = self.search(league, query_json).await?;
            self.cache_search_result_with_ttl(league, query_json, s.clone(), ttl);
            s
        };

        let limit = max_listings.clamp(1, 50);
        if search.ids.is_empty() {
            return Ok((search, Vec::new()));
        }

        let target_ids = &search.ids[..search.ids.len().min(limit)];
        let missing_ids: Vec<String> = target_ids
            .iter()
            .filter(|id| self.get_cached_listing(id).is_none())
            .cloned()
            .collect();

        if !missing_ids.is_empty() {
            let fetched = self
                .fetch(&missing_ids, missing_ids.len(), &search.id, ninja)
                .await?;
            self.cache_listings_with_ttl(&fetched, ttl);
        }

        let mut listings = Vec::with_capacity(target_ids.len());
        for id in target_ids {
            if let Some(mut l) = self.get_cached_listing(id) {
                l.price_ex = ninja.to_ex(l.price_amount, &l.currency);
                l.adjusted_price_ex = l.price_ex.map(|p| (p - l.socketable_value_ex).max(0.0));
                listings.push(l);
            }
        }

        // Fetch-past-spammer loop (Awakened PoE Trade pattern): if batch collapses
        // to < 6 distinct priced sellers, pull additional 10-ID pages (up to 30 IDs) on same search_id.
        let mut fetched_end = target_ids.len();
        let max_expand = search.ids.len().min(30);
        while count_distinct_priced_sellers(&listings) < 6
            && fetched_end < max_expand
            && self.fetch_limiter.spare_tokens() >= 2
        {
            let extra_end = (fetched_end + 10).min(max_expand);
            let extra_ids = &search.ids[fetched_end..extra_end];
            fetched_end = extra_end;
            let extra_missing: Vec<String> = extra_ids
                .iter()
                .filter(|id| self.get_cached_listing(id).is_none())
                .cloned()
                .collect();
            if !extra_missing.is_empty() {
                if let Ok(fetched) = self
                    .fetch(&extra_missing, extra_missing.len(), &search.id, ninja)
                    .await
                {
                    self.cache_listings_with_ttl(&fetched, ttl);
                } else {
                    break;
                }
            }
            for id in extra_ids {
                if let Some(mut l) = self.get_cached_listing(id) {
                    l.price_ex = ninja.to_ex(l.price_amount, &l.currency);
                    l.adjusted_price_ex = l.price_ex.map(|p| (p - l.socketable_value_ex).max(0.0));
                    listings.push(l);
                }
            }
        }

        Ok((search, listings))
    }

    pub async fn search(&self, league: &str, query_json: &Value) -> Result<SearchResult, TradeError> {
        self.search_limiter
            .acquire_or_fail_fast(SOFT_PACE_MAX)
            .await
            .map_err(TradeError::RateLimited)?;
        let url = format!("{}/search/poe2/{}", TRADE_BASE, urlencoding::encode(league));
        let has_auth = self.has_poesessid();
        let resp = self
            .apply_auth_cookie(
                self.http
                    .post(&url)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .json(query_json),
            )
            .send()
            .await?;

        update_limiter_from_resp(&self.search_limiter, &resp);

        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after = header_str(&resp, "retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60);
            self.search_limiter.mark_rate_limited(retry_after);
            if retry_after >= 60 {
                self.fetch_limiter.mark_rate_limited(retry_after);
            }
            self.persist_rate_limits();
            return Err(TradeError::RateLimited(retry_after));
        }
        self.persist_rate_limits();

        let text = resp.text().await?;
        if !status.is_success() {
            return Err(TradeError::Api {
                status: status.as_u16(),
                body: format_api_error(status.as_u16(), &text, has_auth),
            });
        }

        let v: Value = serde_json::from_str(&text)?;
        let id = v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
        let inexact = v.get("inexact").and_then(|x| x.as_bool()).unwrap_or(false);
        let ids = v
            .get("result")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        Ok(SearchResult {
            id,
            total,
            ids,
            inexact,
        })
    }

    pub async fn fetch(
        &self,
        ids: &[String],
        max_n: usize,
        search_id: &str,
        ninja: &NinjaPrices,
    ) -> Result<Vec<Listing>, TradeError> {
        let take_n = ids.len().min(max_n);
        if take_n == 0 {
            return Ok(Vec::new());
        }

        let chunks: Vec<Vec<String>> = ids[..take_n].chunks(10).map(|c| c.to_vec()).collect();
        let cookie = self.current_cookie();
        let mut out = Vec::new();
        let mut first_err: Option<TradeError> = None;
        // Always fetch sequentially (no parallel same-millisecond bursts).
        for chunk in chunks {
            if out.len() >= 10 && self.fetch_limiter.spare_tokens() < 2 {
                break;
            }
            match fetch_chunk(
                &self.http,
                &self.fetch_limiter,
                &self.search_limiter,
                &chunk,
                search_id,
                ninja,
                cookie.as_deref(),
            )
            .await
            {
                Ok(listings) => {
                    self.persist_rate_limits();
                    out.extend(listings);
                }
                Err(e) => {
                    self.persist_rate_limits();
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    if out.len() >= 10 {
                        break;
                    }
                }
            }
        }
        if out.is_empty() {
            if let Some(err) = first_err {
                return Err(err);
            }
        }
        Ok(out)
    }
}

async fn fetch_chunk(
    http: &reqwest::Client,
    limiter: &RateLimiter,
    sibling_limiter: &RateLimiter,
    chunk: &[String],
    search_id: &str,
    ninja: &NinjaPrices,
    cookie_hdr: Option<&str>,
) -> Result<Vec<Listing>, TradeError> {
    limiter
        .acquire_or_fail_fast(SOFT_PACE_MAX)
        .await
        .map_err(TradeError::RateLimited)?;
    let joined = chunk.join(",");
    let url = format!(
        "{}/fetch/{}?query={}",
        TRADE_BASE,
        joined,
        urlencoding::encode(search_id)
    );
    let has_auth = cookie_hdr.is_some();
    let mut req = http
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(cookie) = cookie_hdr {
        req = req.header(reqwest::header::COOKIE, cookie);
    }
    let resp = req.send().await?;

    update_limiter_from_resp(limiter, &resp);

    let status = resp.status();
    if status.as_u16() == 429 {
        let retry_after = header_str(&resp, "retry-after")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(30);
        limiter.mark_rate_limited(retry_after);
        if retry_after >= 60 {
            sibling_limiter.mark_rate_limited(retry_after);
        }
        return Err(TradeError::RateLimited(retry_after));
    }

    let text = resp.text().await?;
    if !status.is_success() {
        return Err(TradeError::Api {
            status: status.as_u16(),
            body: format_api_error(status.as_u16(), &text, has_auth),
        });
    }

    let mut out = Vec::new();
    let v: Value = serde_json::from_str(&text)?;
    if let Some(arr) = v.get("result").and_then(|x| x.as_array()) {
        for entry in arr {
            if let Some(listing) = parse_listing(entry, ninja) {
                out.push(listing);
            }
        }
    }
    Ok(out)
}

fn format_api_error(status: u16, body: &str, has_auth: bool) -> String {
    let trimmed = body.trim_start();
    if trimmed.starts_with('<')
        || ((status == 403 || status == 503) && trimmed.to_ascii_lowercase().contains("cloudflare"))
    {
        if has_auth && (status == 401 || status == 403) {
            return format!(
                "Cloudflare / Trade site blocked request (HTTP {}) — open Trade ↗ or refresh GGG Login",
                status
            );
        }
        return format!(
            "Cloudflare / Trade site blocked request (HTTP {}) — open Trade ↗ in browser",
            status
        );
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if let Some(msg) = v.pointer("/error/message").and_then(|x| x.as_str()) {
            return msg.to_string();
        }
    }
    if trimmed.chars().count() > 160 {
        let mut s: String = trimmed.chars().take(159).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

fn header_str(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

fn update_limiter_from_resp(limiter: &RateLimiter, resp: &reqwest::Response) {
    if let Some(rules_hdr) = header_str(resp, "x-rate-limit-rules") {
        let mut owned_pairs: Vec<(String, Option<String>)> = Vec::new();
        for rule in rules_hdr.split(',').map(|s| s.trim().to_ascii_lowercase()) {
            if rule.is_empty() {
                continue;
            }
            if let Some(lim) = header_str(resp, &format!("x-rate-limit-{}", rule)) {
                let st = header_str(resp, &format!("x-rate-limit-{}-state", rule));
                owned_pairs.push((lim, st));
            }
        }
        if !owned_pairs.is_empty() {
            let refs: Vec<(&str, Option<&str>)> = owned_pairs
                .iter()
                .map(|(l, s)| (l.as_str(), s.as_deref()))
                .collect();
            limiter.update_from_rule_headers(&refs);
            return;
        }
    }
    let limit_hdr = header_str(resp, "x-rate-limit-ip");
    let state_hdr = header_str(resp, "x-rate-limit-ip-state");
    limiter.update_from_headers(limit_hdr.as_deref(), state_hdr.as_deref());
}

fn parse_item_rarity(v: Option<&Value>) -> Rarity {
    match v.and_then(|x| x.as_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("normal") => Rarity::Normal,
        Some("magic") => Rarity::Magic,
        Some("unique") => Rarity::Unique,
        Some("currency") => Rarity::Currency,
        Some("gem") => Rarity::Gem,
        _ => Rarity::Rare,
    }
}

fn json_as_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

fn extract_stat_value(desc: &str) -> Option<f64> {
    let nums: Vec<f64> = RE_STAT_NUM
        .captures_iter(desc)
        .filter_map(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .collect();
    if nums.is_empty() {
        None
    } else if nums.len() == 2 {
        Some((nums[0] + nums[1]) / 2.0)
    } else {
        Some(nums[0])
    }
}

/// Exposed helper for parsing a single GGG Trade2 fetch item JSON entry.
/// Counts distinct sellers among listings with finite positive prices.
pub fn count_distinct_priced_sellers(listings: &[Listing]) -> usize {
    let mut seen = std::collections::HashSet::new();
    let mut anon = 0usize;
    for l in listings {
        let valid = l
            .adjusted_price_ex
            .or(l.price_ex)
            .is_some_and(|p| p.is_finite() && p > 0.0);
        if !valid {
            continue;
        }
        let acct = l.account.trim().to_ascii_lowercase();
        if acct.is_empty() {
            anon += 1;
        } else {
            seen.insert(acct);
        }
    }
    seen.len() + anon
}

pub fn parse_listing_json(entry: &Value, ninja: &NinjaPrices) -> Option<Listing> {
    parse_listing(entry, ninja)
}

fn parse_listing(entry: &Value, ninja: &NinjaPrices) -> Option<Listing> {
    let price_obj = entry.pointer("/listing/price")?;
    let price_amount = price_obj.get("amount").and_then(|v| v.as_f64())?;
    let currency = price_obj
        .get("currency")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let price_ex = ninja.to_ex(price_amount, &currency);
    let has_fee = entry.pointer("/listing/fee").is_some();
    let price_type = price_obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let item_note = entry
        .pointer("/item/note")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let buyout_kind = if has_fee {
        BuyoutKind::InstantBuyout
    } else if price_type.eq_ignore_ascii_case("~b/o") || item_note.contains("~b/o") {
        BuyoutKind::WhisperBuyout
    } else {
        BuyoutKind::DumpTab
    };

    let indexed = entry
        .pointer("/listing/indexed")
        .and_then(|v| v.as_str())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));

    let account = entry
        .pointer("/listing/account/name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let seller_status = match entry.pointer("/listing/account/online") {
        Some(v) if v.is_object() => {
            if v.get("status")
                .and_then(|s| s.as_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("afk"))
            {
                SellerStatus::Afk
            } else {
                SellerStatus::Online
            }
        }
        _ => SellerStatus::Offline,
    };

    let listing_id = entry
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let item = entry.get("item");
    let name = item
        .and_then(|i| i.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let type_line = item
        .and_then(|i| i.get("typeLine"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let ilvl = item
        .and_then(|i| i.get("ilvl"))
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);
    let corrupted = item
        .and_then(|i| i.get("corrupted"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let rarity = parse_item_rarity(item.and_then(|i| i.get("rarity")));
    let icon = item
        .and_then(|i| i.get("icon"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let quality = item
        .and_then(|i| i.get("properties"))
        .and_then(|v| v.as_array())
        .and_then(|props| {
            props.iter().find_map(|p| {
                let p_name = p.get("name").and_then(|x| x.as_str())?;
                if p_name.eq_ignore_ascii_case("quality")
                    || p_name.to_ascii_lowercase().starts_with("quality (")
                {
                    let s = p
                        .get("values")
                        .and_then(|vals| vals.as_array())
                        .and_then(|vals| vals.first())
                        .and_then(|pair| pair.as_array())
                        .and_then(|pair| pair.first())
                        .and_then(|x| x.as_str())?;
                    s.trim_matches(|c: char| !c.is_ascii_digit()).parse::<u32>().ok()
                } else {
                    None
                }
            })
        });
    let sockets = item
        .and_then(|i| i.get("sockets"))
        .and_then(|v| v.as_array())
        .map(|a| a.len() as u32)
        .unwrap_or(0);
    let socketed_items: Vec<String> = item
        .and_then(|i| i.get("socketedItems"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|si| {
                    si.get("typeLine")
                        .or_else(|| si.get("baseType"))
                        .and_then(|x| x.as_str())
                        .map(|s| strip_markup(s))
                        .filter(|s| !s.is_empty())
                })
                .collect()
        })
        .unwrap_or_default();

    let ext = item.and_then(|i| i.get("extended"));
    let get_ext_f64 = |k: &str| {
        ext.and_then(|e| e.get(k))
            .and_then(|v| v.as_f64())
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    let dps = get_ext_f64("dps");
    let pdps = get_ext_f64("pdps");
    let edps = get_ext_f64("edps");
    let ar = get_ext_f64("ar");
    let ev = get_ext_f64("ev");
    let es = get_ext_f64("es");

    let extract_mod_tier = |group: &str, display_idx: usize, mod_val: &Value| -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        // v2 object format: `{ description, mods: [{ tier: "S2" }] }`
        if let Some(arr) = mod_val.get("mods").and_then(|v| v.as_array()) {
            for mobj in arr {
                if let Some(t) = mobj
                    .get("tier")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    parts.push(t.to_string());
                }
            }
            if !parts.is_empty() {
                return Some(parts.join("+"));
            }
        }
        // v1 format: `extended.hashes.<group>[display_idx][1]` -> `extended.mods.<group>[mod_idx].tier`
        let mod_indices = ext
            .and_then(|e| e.get("hashes"))
            .and_then(|h| h.get(group))
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.get(display_idx))
            .and_then(|entry| entry.as_array())
            .and_then(|pair| pair.get(1))
            .and_then(|v| v.as_array())?;
        let ext_mods = ext
            .and_then(|e| e.get("mods"))
            .and_then(|m| m.get(group))
            .and_then(|v| v.as_array())?;
        for idx_v in mod_indices {
            if let Some(mi) = idx_v.as_u64() {
                if let Some(t) = ext_mods
                    .get(mi as usize)
                    .and_then(|mobj| mobj.get("tier"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    parts.push(t.to_string());
                }
            }
        }
        (!parts.is_empty()).then(|| parts.join("+"))
    };

    let mut mods = Vec::new();
    let mut implicit_mods = Vec::new();
    let mut rune_mods = Vec::new();
    let mut fractured_mods = Vec::new();
    let mut fractured_tiers = Vec::new();
    let mut explicit_mods = Vec::new();
    let mut explicit_tiers = Vec::new();
    let mut desecrated_mods = Vec::new();
    let mut crafted_mods = Vec::new();
    let mut enchant_mods = Vec::new();
    let mut stat_values = Vec::new();
    for key in [
        "implicitMods",
        "runeMods",
        "explicitMods",
        "fracturedMods",
        "desecratedMods",
        "craftedMods",
        "enchantMods",
    ] {
        if let Some(arr) = item.and_then(|i| i.get(key)).and_then(|v| v.as_array()) {
            for (idx, m) in arr.iter().enumerate() {
                let txt = if let Some(s) = m.as_str() {
                    Some(strip_markup(s))
                } else {
                    m.get("description")
                        .and_then(|d| d.as_str())
                        .map(strip_markup)
                };
                if let Some(t) = txt {
                    if !t.is_empty() {
                        match key {
                            "implicitMods" => implicit_mods.push(t.clone()),
                            "runeMods" => rune_mods.push(t.clone()),
                            "fracturedMods" => {
                                fractured_mods.push(t.clone());
                                fractured_tiers.push(extract_mod_tier("fractured", idx, m));
                            }
                            "desecratedMods" => {
                                desecrated_mods.push(t.clone());
                                explicit_mods.push(t.clone());
                                explicit_tiers.push(extract_mod_tier("desecrated", idx, m));
                            }
                            "craftedMods" => {
                                crafted_mods.push(t.clone());
                                explicit_mods.push(t.clone());
                                explicit_tiers.push(extract_mod_tier("crafted", idx, m));
                            }
                            "enchantMods" => {
                                enchant_mods.push(t.clone());
                            }
                            "explicitMods" => {
                                explicit_mods.push(t.clone());
                                explicit_tiers.push(extract_mod_tier("explicit", idx, m));
                            }
                            _ => {}
                        }
                        mods.push(t);
                    }
                }
            }
        }
    }

    // Read raw per-group arrays aligned with `extended.hashes` indices.
    let raw_group_lines = |group: &str| -> Vec<String> {
        let field = match group {
            "explicit" => "explicitMods",
            "implicit" => "implicitMods",
            "fractured" => "fracturedMods",
            "desecrated" => "desecratedMods",
            "rune" => "runeMods",
            "enchant" => "enchantMods",
            "crafted" => "craftedMods",
            _ => return Vec::new(),
        };
        item.and_then(|i| i.get(field))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|m| {
                        m.as_str()
                            .map(strip_markup)
                            .or_else(|| {
                                m.get("description")
                                    .and_then(|d| d.as_str())
                                    .map(strip_markup)
                            })
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    // Extract crit chance & APS from item properties when present.
    let get_prop_f64 = |needle: &str| -> Option<f64> {
        item.and_then(|i| i.get("properties"))
            .and_then(|v| v.as_array())
            .and_then(|props| {
                props.iter().find_map(|p| {
                    let pname = p.get("name").and_then(|x| x.as_str())?.to_ascii_lowercase();
                    if pname.contains(needle) {
                        let s = p
                            .get("values")
                            .and_then(|vals| vals.as_array())
                            .and_then(|vals| vals.first())
                            .and_then(|pair| pair.as_array())
                            .and_then(|pair| pair.first())
                            .and_then(|x| x.as_str())?;
                        extract_stat_value(s)
                    } else {
                        None
                    }
                })
            })
    };
    let crit = get_prop_f64("critical hit chance");
    let aps = get_prop_f64("attacks per second");

    // Extract real prefix/suffix counts from `extended.mods` (tiers like "P1", "S2").
    let mut prefix_cnt: u32 = 0;
    let mut suffix_cnt: u32 = 0;
    let mut saw_ext_mods = false;
    if let Some(emods) = ext.and_then(|e| e.get("mods")).and_then(|v| v.as_object()) {
        for g in ["explicit", "fractured", "desecrated", "crafted"] {
            if let Some(arr) = emods.get(g).and_then(|v| v.as_array()) {
                for mobj in arr {
                    if let Some(tier) = mobj.get("tier").and_then(|v| v.as_str()) {
                        let first = tier.chars().next().unwrap_or(' ');
                        if first.eq_ignore_ascii_case(&'P') {
                            prefix_cnt += 1;
                            saw_ext_mods = true;
                        } else if first.eq_ignore_ascii_case(&'S') {
                            suffix_cnt += 1;
                            saw_ext_mods = true;
                        }
                    }
                }
            }
        }
    }
    let max_per_side: u32 = if type_line.to_ascii_lowercase().contains("jewel") {
        2
    } else {
        3
    };
    if saw_ext_mods {
        stat_values.push(("__open_p".to_string(), max_per_side.saturating_sub(prefix_cnt) as f64));
        stat_values.push(("__open_s".to_string(), max_per_side.saturating_sub(suffix_cnt) as f64));
    }
    if !fractured_mods.is_empty() {
        stat_values.push(("__fractured".to_string(), 1.0));
    }
    stat_values.push(("__sockets".to_string(), sockets as f64));
    if let Some(q) = quality {
        stat_values.push(("__quality".to_string(), q as f64));
    }
    if let Some(v) = crit {
        stat_values.push(("__crit".to_string(), v));
    }
    if let Some(v) = aps {
        stat_values.push(("__aps".to_string(), v));
    }

    if let Some(v) = dps {
        stat_values.push(("__dps".to_string(), v));
    }
    if let Some(v) = pdps {
        stat_values.push(("__pdps".to_string(), v));
    }
    if let Some(v) = edps {
        stat_values.push(("__edps".to_string(), v));
    }
    if let Some(v) = ar {
        stat_values.push(("__ar".to_string(), v));
    }
    if let Some(v) = ev {
        stat_values.push(("__ev".to_string(), v));
    }
    if let Some(v) = es {
        stat_values.push(("__es".to_string(), v));
    }
    if let Some(l) = ilvl {
        stat_values.push(("__ilvl".to_string(), l as f64));
    }

    // Extract exact (hash, avg_val) from `extended.mods.<group>[].magnitudes[]` first
    // because `item.<group>Mods` line order does NOT match `extended.hashes` indices.
    let mut stat_ids = Vec::new();
    let mut mag_totals: HashMap<String, f64> = HashMap::new();
    if let Some(emods) = ext.and_then(|e| e.get("mods")).and_then(|v| v.as_object()) {
        for (_group, list) in emods {
            if let Some(arr) = list.as_array() {
                for mobj in arr {
                    if let Some(mags) = mobj.get("magnitudes").and_then(|v| v.as_array()) {
                        for mag in mags {
                            let Some(hash) = mag.get("hash").and_then(|v| v.as_str()) else {
                                continue;
                            };
                            let min_v = mag.get("min").and_then(json_as_f64);
                            let max_v = mag.get("max").and_then(json_as_f64);
                            let val = match (min_v, max_v) {
                                (Some(a), Some(b)) => (a + b) / 2.0,
                                (Some(a), None) => a,
                                (None, Some(b)) => b,
                                (None, None) => continue,
                            };
                            if !val.is_finite() {
                                continue;
                            }
                            *mag_totals.entry(hash.to_string()).or_insert(0.0) += val;
                        }
                    }
                }
            }
        }
    }
    let has_mag_hash: std::collections::HashSet<String> = mag_totals.keys().cloned().collect();
    for (hash, total) in mag_totals {
        stat_ids.push(hash.clone());
        stat_values.push((hash, total));
    }

    // Fallback: extract hashes/values from `extended.hashes` only for IDs not covered by `magnitudes`.
    if let Some(hashes) = ext
        .and_then(|e| e.get("hashes"))
        .and_then(|v| v.as_object())
    {
        for (group, list) in hashes {
            let lines = raw_group_lines(group);
            if let Some(arr) = list.as_array() {
                for pair in arr {
                    let Some(pair_arr) = pair.as_array() else {
                        continue;
                    };
                    let Some(id) = pair_arr.first().and_then(|x| x.as_str()) else {
                        continue;
                    };
                    if has_mag_hash.contains(id) {
                        continue;
                    }
                    stat_ids.push(id.to_string());
                    if let Some(indices) = pair_arr.get(1).and_then(|x| x.as_array()) {
                        for idx_v in indices {
                            if let Some(idx) = idx_v.as_u64() {
                                if let Some(line) = lines.get(idx as usize) {
                                    if let Some(val) = extract_stat_value(line) {
                                        stat_values.push((id.to_string(), val));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Compute canonical summary chase stats so ML training matches inference identically.
    let (ele_res, chaos_res, life, ms, skills, spirit, rarity_iir, chase) =
        crate::ml::summarize_mod_lines(&mods, sockets);
    if ele_res > 0.0 {
        stat_values.push(("__ele_res".to_string(), ele_res));
    }
    if chaos_res > 0.0 {
        stat_values.push(("__chaos_res".to_string(), chaos_res));
    }
    if life > 0.0 {
        stat_values.push(("__life".to_string(), life));
    }
    if ms > 0.0 {
        stat_values.push(("__ms".to_string(), ms));
    }
    if skills > 0.0 {
        stat_values.push(("__skills".to_string(), skills));
    }
    if spirit > 0.0 {
        stat_values.push(("__spirit".to_string(), spirit));
    }
    if rarity_iir > 0.0 {
        stat_values.push(("__rarity".to_string(), rarity_iir));
    }
    if chase > 0.0 {
        stat_values.push(("__chase".to_string(), chase));
    }

    Some(Listing {
        listing_id,
        price_amount,
        currency,
        price_ex,
        socketable_value_ex: 0.0,
        adjusted_price_ex: price_ex,
        indexed,
        account,
        seller_status,
        item_summary: ItemSummary {
            name,
            type_line,
            ilvl,
            mods,
            corrupted,
            rarity,
            dps,
            pdps,
            edps,
            ar,
            ev,
            es,
            icon,
            quality,
            sockets,
            socketed_items,
            implicit_mods,
            rune_mods,
            fractured_mods,
            enchant_mods,
            explicit_mods,
            fractured_tiers,
            explicit_tiers,
        },
        stat_ids,
        stat_values,
        buyout_kind,
        similarity_score: 1.0,
        diff_summary: None,
    })
}
