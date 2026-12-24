use crate::item::Rarity;
use crate::ninja::NinjaPrices;
use crate::parser::strip_markup;
use crate::ratelimit::RateLimiter;
use crate::stats::DEFAULT_USER_AGENT;
use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

const TRADE_BASE: &str = "https://www.pathofexile.com/api/trade2";
const LEAGUES_URL: &str = "https://www.pathofexile.com/api/trade2/data/leagues";
const CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_CACHE_ENTRIES: usize = 64;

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
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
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

    /// Lightweight HEAD request to keep the TLS socket to pathofexile.com warm.
    pub async fn warm_connection(&self) {
        let _ = self.http.head(LEAGUES_URL).send().await;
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

        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, v| v.at.elapsed() < CACHE_TTL);
        if cache.len() >= MAX_CACHE_ENTRIES {
            if let Some(oldest_key) = cache
                .iter()
                .min_by_key(|(_, v)| v.at)
                .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest_key);
            }
        }
        cache.insert(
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
        self.search_limiter
            .acquire_or_fail_fast(Duration::from_secs(2))
            .await
            .map_err(TradeError::RateLimited)?;
        let url = format!("{}/search/poe2/{}", TRADE_BASE, urlencoding::encode(league));
        let resp = self.http.post(&url).json(query_json).send().await?;

        update_limiter_from_resp(&self.search_limiter, &resp);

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
        let take_n = ids.len().min(max_n);
        if take_n == 0 {
            return Ok(Vec::new());
        }

        let chunks: Vec<Vec<String>> = ids[..take_n].chunks(10).map(|c| c.to_vec()).collect();
        if chunks.len() == 1 {
            return fetch_chunk(&self.http, &self.fetch_limiter, &chunks[0], search_id, ninja).await;
        }

        // Run multiple fetch chunks concurrently to cut Narrow fetch time roughly in half.
        let mut handles = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let http = self.http.clone();
            let limiter = self.fetch_limiter.clone();
            let sid = search_id.to_string();
            let ninja_c = ninja.clone();
            handles.push(tokio::spawn(async move {
                fetch_chunk(&http, &limiter, &chunk, &sid, &ninja_c).await
            }));
        }

        let mut out = Vec::new();
        let mut first_err: Option<TradeError> = None;
        for h in handles {
            match h.await {
                Ok(Ok(listings)) => out.extend(listings),
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(_) => {}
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
    chunk: &[String],
    search_id: &str,
    ninja: &NinjaPrices,
) -> Result<Vec<Listing>, TradeError> {
    limiter
        .acquire_or_fail_fast(Duration::from_secs(2))
        .await
        .map_err(TradeError::RateLimited)?;
    let joined = chunk.join(",");
    let url = format!(
        "{}/fetch/{}?query={}",
        TRADE_BASE,
        joined,
        urlencoding::encode(search_id)
    );
    let resp = http.get(&url).send().await?;

    update_limiter_from_resp(limiter, &resp);

    let status = resp.status();
    if status.as_u16() == 429 {
        let retry_after = header_str(&resp, "retry-after")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(30);
        limiter.mark_rate_limited(retry_after);
        return Err(TradeError::RateLimited(retry_after));
    }

    let text = resp.text().await?;
    if !status.is_success() {
        return Err(TradeError::Api {
            status: status.as_u16(),
            body: text,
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

fn header_str(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

fn update_limiter_from_resp(limiter: &RateLimiter, resp: &reqwest::Response) {
    if let Some(rules_hdr) = header_str(resp, "x-rate-limit-rules") {
        let mut limits = Vec::new();
        let mut states = Vec::new();
        for rule in rules_hdr.split(',').map(|s| s.trim().to_ascii_lowercase()) {
            if rule.is_empty() {
                continue;
            }
            if let Some(lim) = header_str(resp, &format!("x-rate-limit-{}", rule)) {
                limits.push(lim);
                if let Some(st) = header_str(resp, &format!("x-rate-limit-{}-state", rule)) {
                    states.push(st);
                }
            }
        }
        if !limits.is_empty() {
            let joined_lim = limits.join(",");
            let joined_st = states.join(",");
            limiter.update_from_headers(
                Some(&joined_lim),
                (!joined_st.is_empty()).then_some(joined_st.as_str()),
            );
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

    let mut mods = Vec::new();
    let mut implicit_mods = Vec::new();
    let mut rune_mods = Vec::new();
    let mut fractured_mods = Vec::new();
    let mut explicit_mods = Vec::new();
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
                        match key {
                            "implicitMods" => implicit_mods.push(t.clone()),
                            "runeMods" => rune_mods.push(t.clone()),
                            "fracturedMods" => fractured_mods.push(t.clone()),
                            "desecratedMods" => {
                                desecrated_mods.push(t.clone());
                                explicit_mods.push(t.clone());
                            }
                            "craftedMods" => {
                                crafted_mods.push(t.clone());
                                explicit_mods.push(t.clone());
                            }
                            "enchantMods" => {
                                enchant_mods.push(t.clone());
                            }
                            "explicitMods" => explicit_mods.push(t.clone()),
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

    // Extract canonical mod hashes + numeric values from `extended.hashes`.
    let mut stat_ids = Vec::new();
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
        },
        stat_ids,
        stat_values,
        buyout_kind,
        similarity_score: 1.0,
        diff_summary: None,
    })
}
