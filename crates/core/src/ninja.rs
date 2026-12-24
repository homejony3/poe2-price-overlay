use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use thiserror::Error;

const NINJA_OVERVIEW_URL: &str = "https://poe.ninja/poe2/api/economy/exchange/current/overview";
const NINJA_CATEGORIES: &[&str] = &[
    "Currency",
    "Fragments",
    "Runes",
    "Essences",
    "SoulCores",
    "Idols",
    "Ritual",
    "Expedition",
    "Delirium",
    "Breach",
    "Abyss",
    "UncutGems",
    "LineageSupportGems",
];

#[derive(Debug, Error)]
pub enum NinjaError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Parse error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NinjaPrices {
    pub league: String,
    pub last_fetched_utc: Option<DateTime<Utc>>,
    pub divine_in_ex: Option<f64>,
    /// Lowercase item name -> price in Exalted Orbs.
    pub by_name: HashMap<String, f64>,
    /// Lowercase ninja/trade id -> price in Exalted Orbs.
    pub by_id: HashMap<String, f64>,
    /// Optional 7-day percent change by lowercase name.
    pub sparkline_change: HashMap<String, f64>,
    /// Lowercase item name -> poe.ninja image URL.
    #[serde(default)]
    pub images_by_name: HashMap<String, String>,
    /// Lowercase item id -> poe.ninja image URL.
    #[serde(default)]
    pub images_by_id: HashMap<String, String>,
}

impl NinjaPrices {
    pub fn empty(league: impl Into<String>) -> Self {
        let mut by_id = HashMap::new();
        by_id.insert("exalted".to_string(), 1.0);
        let mut by_name = HashMap::new();
        by_name.insert("exalted orb".to_string(), 1.0);
        Self {
            league: league.into(),
            last_fetched_utc: None,
            divine_in_ex: None,
            by_name,
            by_id,
            sparkline_change: HashMap::new(),
            images_by_name: HashMap::new(),
            images_by_id: HashMap::new(),
        }
    }

    pub fn is_stale(&self) -> bool {
        match self.last_fetched_utc {
            None => true,
            Some(ts) => Utc::now().signed_duration_since(ts) >= Duration::minutes(30),
        }
    }

    /// Converts an amount of a trade currency id (e.g. `"exalted"`, `"divine"`, `"chaos"`) to Exalted Orbs.
    pub fn to_ex(&self, amount: f64, currency_id: &str) -> Option<f64> {
        if !amount.is_finite() {
            return None;
        }
        let cid = currency_id.trim().to_ascii_lowercase();
        if matches!(cid.as_str(), "exalted" | "exalt" | "exalted-orb") {
            return Some(amount);
        }
        if matches!(cid.as_str(), "divine" | "div" | "divine-orb") {
            return self.divine_in_ex.map(|d| amount * d);
        }
        if let Some(&rate) = self.by_id.get(&cid) {
            return Some(amount * rate);
        }
        // Fallback alias normalization (`greater-chaos` vs `greater_chaos` etc.)
        let dashed = cid.replace('_', "-");
        if let Some(&rate) = self.by_id.get(&dashed) {
            return Some(amount * rate);
        }
        if let Some(&rate) = self.by_name.get(&cid) {
            return Some(amount * rate);
        }
        None
    }

    /// Looks up a stackable item's Exalted Orb price by exact item name (case-insensitive).
    pub fn lookup(&self, name: &str) -> Option<f64> {
        let key = name.trim().to_ascii_lowercase();
        if key == "exalted orb" {
            return Some(1.0);
        }
        if let Some(&v) = self.by_name.get(&key) {
            return Some(v);
        }
        self.by_id.get(&key).copied()
    }

    pub fn lookup_change_pct(&self, name: &str) -> Option<f64> {
        let key = name.trim().to_ascii_lowercase();
        self.sparkline_change.get(&key).copied()
    }

    pub fn lookup_image(&self, name: &str) -> Option<&str> {
        let key = name.trim().to_ascii_lowercase();
        self.images_by_name
            .get(&key)
            .or_else(|| self.images_by_id.get(&key))
            .map(|s| s.as_str())
    }

    pub fn cache_path(cache_dir: &Path, league: &str) -> std::path::PathBuf {
        let safe: String = league
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        cache_dir.join(format!("ninja_{}.json", safe.to_ascii_lowercase()))
    }

    pub fn load_cache(cache_dir: &Path, league: &str) -> Option<Self> {
        let path = Self::cache_path(cache_dir, league);
        let raw = fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn save_cache(&self, cache_dir: &Path) -> Result<(), NinjaError> {
        fs::create_dir_all(cache_dir)?;
        let path = Self::cache_path(cache_dir, &self.league);
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Loads cached prices or refreshes concurrently from poe.ninja when stale (>30m).
    pub async fn load_or_refresh(
        client: &reqwest::Client,
        cache_dir: &Path,
        league: &str,
        force_refresh: bool,
    ) -> Self {
        if !force_refresh {
            if let Some(cached) = Self::load_cache(cache_dir, league) {
                if !cached.is_stale() && cached.by_name.len() > 5 && !cached.images_by_name.is_empty() {
                    return cached;
                }
            }
        }

        match Self::fetch_live(client, league).await {
            Ok(fresh) => {
                let _ = fresh.save_cache(cache_dir);
                fresh
            }
            Err(_) => Self::load_cache(cache_dir, league).unwrap_or_else(|| Self::empty(league)),
        }
    }

    pub async fn fetch_live(client: &reqwest::Client, league: &str) -> Result<Self, NinjaError> {
        let mut out = Self::empty(league);
        let mut handles = Vec::with_capacity(NINJA_CATEGORIES.len());
        for &cat in NINJA_CATEGORIES {
            let client_owned = client.clone();
            let league_owned = league.to_string();
            handles.push(tokio::spawn(async move {
                fetch_ninja_category(&client_owned, &league_owned, cat).await
            }));
        }

        let mut ok_count = 0usize;
        let mut divine_in_ex: Option<f64> = None;
        let mut raw_categories: Vec<Value> = Vec::new();
        for h in handles {
            if let Ok(Ok(json)) = h.await {
                ok_count += 1;
                if divine_in_ex.is_none() {
                    if let Some(rate) = json
                        .pointer("/core/rates/exalted")
                        .and_then(|v| v.as_f64())
                        .filter(|v| v.is_finite() && *v > 0.0)
                    {
                        divine_in_ex = Some(rate);
                    }
                }
                raw_categories.push(json);
            }
        }

        // Fallback: derive divine/exalted rate from overview lines when `/core/rates/exalted` is absent.
        if divine_in_ex.is_none() {
            for json in &raw_categories {
                let core_primary = json
                    .pointer("/core/primary")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if let Some(lines) = json.get("lines").and_then(|v| v.as_array()) {
                    for line in lines {
                        let id = line
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let pv = line.get("primaryValue").and_then(|v| v.as_f64());
                        if let Some(v) = pv.filter(|x| x.is_finite() && *x > 0.0) {
                            if id == "exalted" && core_primary == "divine" {
                                divine_in_ex = Some(1.0 / v);
                                break;
                            } else if id == "divine" && core_primary == "exalted" {
                                divine_in_ex = Some(v);
                                break;
                            }
                        }
                    }
                }
                if divine_in_ex.is_some() {
                    break;
                }
            }
        }

        let Some(div_ex) = divine_in_ex else {
            return Err(NinjaError::Parse(
                "missing divine/exalted exchange rate".to_string(),
            ));
        };
        out.divine_in_ex = Some(div_ex);
        out.by_id.insert("divine".to_string(), div_ex);
        out.by_name.insert("divine orb".to_string(), div_ex);

        for json in raw_categories {
            let mut id_to_name: HashMap<String, String> = HashMap::new();
            if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    if let (Some(id), Some(name)) = (
                        item.get("id").and_then(|v| v.as_str()),
                        item.get("name").and_then(|v| v.as_str()),
                    ) {
                        id_to_name.insert(id.to_string(), name.to_string());
                        if let Some(img) = item
                            .get("image")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            out.images_by_id
                                .entry(id.trim().to_ascii_lowercase())
                                .or_insert_with(|| img.to_string());
                            out.images_by_name
                                .entry(name.trim().to_ascii_lowercase())
                                .or_insert_with(|| img.to_string());
                        }
                    }
                }
            }
            if let Some(core_items) = json.pointer("/core/items").and_then(|v| v.as_array()) {
                for item in core_items {
                    if let (Some(id), Some(name)) = (
                        item.get("id").and_then(|v| v.as_str()),
                        item.get("name").and_then(|v| v.as_str()),
                    ) {
                        id_to_name.entry(id.to_string()).or_insert_with(|| name.to_string());
                        if let Some(img) = item
                            .get("image")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            out.images_by_id
                                .entry(id.trim().to_ascii_lowercase())
                                .or_insert_with(|| img.to_string());
                            out.images_by_name
                                .entry(name.trim().to_ascii_lowercase())
                                .or_insert_with(|| img.to_string());
                        }
                    }
                }
            }

            if let Some(lines) = json.get("lines").and_then(|v| v.as_array()) {
                for line in lines {
                    let Some(id) = line.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some(primary_val) = line.get("primaryValue").and_then(|v| v.as_f64()) else {
                        continue;
                    };
                    if !primary_val.is_finite() || primary_val <= 0.0 {
                        continue;
                    }
                    let price_ex = if id.eq_ignore_ascii_case("exalted") {
                        1.0
                    } else if id.eq_ignore_ascii_case("divine") {
                        div_ex
                    } else {
                        primary_val * div_ex
                    };

                    let id_low = id.trim().to_ascii_lowercase();
                    out.by_id.insert(id_low.clone(), price_ex);
                    if let Some(name) = id_to_name.get(id) {
                        let name_low = name.trim().to_ascii_lowercase();
                        out.by_name.insert(name_low.clone(), price_ex);
                        if let Some(chg) = line
                            .pointer("/sparkline/totalChange")
                            .and_then(|v| v.as_f64())
                        {
                            out.sparkline_change.insert(name_low, chg);
                        }
                    }
                }
            }
        }

        if ok_count > 0 {
            out.last_fetched_utc = Some(Utc::now());
        }
        Ok(out)
    }
}

async fn fetch_ninja_category(
    client: &reqwest::Client,
    league: &str,
    category: &'static str,
) -> Result<Value, NinjaError> {
    let resp = client
        .get(NINJA_OVERVIEW_URL)
        .query(&[("league", league), ("type", category)])
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.json::<Value>().await?)
}
