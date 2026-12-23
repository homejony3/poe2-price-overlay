use crate::ninja::NinjaPrices;
use crate::parser::strip_markup;
use crate::ratelimit::RateLimiter;
use crate::stats::DEFAULT_USER_AGENT;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

const TRADE_BASE: &str = "https://www.pathofexile.com/api/trade2";
const LEAGUES_URL: &str = "https://www.pathofexile.com/api/trade2/data/leagues";
const CACHE_TTL: Duration = Duration::from_secs(600);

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemSummary {
    pub name: String,
    pub type_line: String,
    pub ilvl: Option<u32>,
    pub mods: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listing {
    pub price_amount: f64,
    pub currency: String,
    pub price_ex: Option<f64>,
    pub indexed: Option<DateTime<Utc>>,
    pub account: String,
    pub item_summary: ItemSummary,
    pub stat_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    at: Instant,
    search: SearchResult,
    listings: Vec<Listing>,
}

pub struct TradeClient {
    http: reqwest::Client,
    pub search_limiter: Arc<RateLimiter>,
    pub fetch_limiter: Arc<RateLimiter>,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl TradeClient {
    pub fn new() -> Result<Self, TradeError> {
        let http = reqwest::Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .gzip(true)
            .timeout(Duration::from_secs(20))
            .build()?;
        Ok(Self {
            http,
            search_limiter: Arc::new(RateLimiter::search_default()),
            fetch_limiter: Arc::new(RateLimiter::fetch_default()),
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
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

    pub fn trade_url(league: &str, search_id: &str) -> String {
        format!(
            "https://www.pathofexile.com/trade2/search/poe2/{}/{}",
            urlencoding::encode(league),
            urlencoding::encode(search_id)
        )
    }

    pub async fn fetch_leagues(&self) -> Result<Vec<String>, TradeError> {
        let resp = self.http.get(LEAGUES_URL).send().await?;
        let status = resp.status();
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

    /// Runs a trade2 search, returning cached `(SearchResult, Vec<Listing>)` if queried within 10 minutes.
    pub async fn search_and_fetch(
        &self,
        league: &str,
        query_json: &Value,
        max_listings: usize,
        ninja: &NinjaPrices,
    ) -> Result<(SearchResult, Vec<Listing>), TradeError> {
        let cache_key = format!("{}::{}::{}", league, max_listings, query_json);
        if let Some(entry) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
            .cloned()
        {
            if entry.at.elapsed() < CACHE_TTL {
                return Ok((entry.search, entry.listings));
            }
        }

        let search = self.search(league, query_json).await?;
        let limit = max_listings.clamp(1, 50);
        let listings = if search.ids.is_empty() {
            Vec::new()
        } else {
            self.fetch(&search.ids, limit, &search.id, ninja).await?
        };

        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                cache_key,
                CacheEntry {
                    at: Instant::now(),
                    search: search.clone(),
                    listings: listings.clone(),
                },
            );

        Ok((search, listings))
    }

    pub async fn search(&self, league: &str, query_json: &Value) -> Result<SearchResult, TradeError> {
        self.search_limiter.acquire().await;
        let url = format!("{}/search/poe2/{}", TRADE_BASE, urlencoding::encode(league));
        let resp = self.http.post(&url).json(query_json).send().await?;

        let limit_hdr = header_str(&resp, "x-rate-limit-ip");
        let state_hdr = header_str(&resp, "x-rate-limit-ip-state");
        self.search_limiter
            .update_from_headers(limit_hdr.as_deref(), state_hdr.as_deref());

        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after = header_str(&resp, "retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(60);
            self.search_limiter.mark_rate_limited(retry_after);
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
        let id = v
            .get("id")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        let total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
        let ids = v
            .get("result")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        Ok(SearchResult { id, total, ids })
    }

    pub async fn fetch(
        &self,
        ids: &[String],
        max_n: usize,
        search_id: &str,
        ninja: &NinjaPrices,
    ) -> Result<Vec<Listing>, TradeError> {
        let mut out = Vec::new();
        let take_n = ids.len().min(max_n);
        for chunk in ids[..take_n].chunks(10) {
            self.fetch_limiter.acquire().await;
            let joined = chunk.join(",");
            let url = format!(
                "{}/fetch/{}?query={}",
                TRADE_BASE,
                joined,
                urlencoding::encode(search_id)
            );
            let resp = self.http.get(&url).send().await?;

            let limit_hdr = header_str(&resp, "x-rate-limit-ip");
            let state_hdr = header_str(&resp, "x-rate-limit-ip-state");
            self.fetch_limiter
                .update_from_headers(limit_hdr.as_deref(), state_hdr.as_deref());

            let status = resp.status();
            if status.as_u16() == 429 {
                let retry_after = header_str(&resp, "retry-after")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(30);
                self.fetch_limiter.mark_rate_limited(retry_after);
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
            if let Some(arr) = v.get("result").and_then(|x| x.as_array()) {
                for entry in arr {
                    if let Some(listing) = parse_listing(entry, ninja) {
                        out.push(listing);
                    }
                }
            }
        }
        Ok(out)
    }
}

fn header_str(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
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

    let mut mods = Vec::new();
    for key in ["implicitMods", "explicitMods", "fracturedMods", "desecratedMods", "enchantMods"] {
        if let Some(arr) = item.and_then(|i| i.get(key)).and_then(|v| v.as_array()) {
            for m in arr {
                let txt = if let Some(s) = m.as_str() {
                    Some(strip_markup(s))
                } else {
                    m.get("description")
                        .and_then(|d| d.as_str())
                        .map(strip_markup)
                };
                if let Some(t) = txt {
                    if !t.is_empty() {
                        mods.push(t);
                    }
                }
            }
        }
    }

    let mut stat_ids = Vec::new();
    if let Some(hashes) = item
        .and_then(|i| i.pointer("/extended/hashes"))
        .and_then(|v| v.as_object())
    {
        for (_group, list) in hashes {
            if let Some(arr) = list.as_array() {
                for pair in arr {
                    if let Some(id) = pair
                        .as_array()
                        .and_then(|p| p.first())
                        .and_then(|x| x.as_str())
                    {
                        stat_ids.push(id.to_string());
                    }
                }
            }
        }
    }

    Some(Listing {
        price_amount,
        currency,
        price_ex,
        indexed,
        account,
        item_summary: ItemSummary {
            name,
            type_line,
            ilvl,
            mods,
        },
        stat_ids,
    })
}
