use crate::item::{ParsedItem, Rarity};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use thiserror::Error;

pub const NINJA_SCHEMA_VERSION: u32 = 3;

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
    "Verisium",
    "Forgemarks",
];

const NINJA_STASH_ITEM_URL: &str = "https://poe.ninja/poe2/api/economy/stash/current/item/overview";
const NINJA_STASH_CATEGORIES: &[&str] = &[
    "UniqueWeapons",
    "UniqueArmours",
    "UniqueAccessories",
    "UniqueFlasks",
    "UniqueCharms",
    "UniqueJewels",
    "UniqueSanctumRelics",
    "UniqueTablets",
    "PrecursorTablets",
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
pub struct BuildMetaSnapshot {
    pub total_characters: u64,
    /// Lowercase ascendancy name -> ladder percentage (0..100).
    pub ascendancy_shares: HashMap<String, f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NinjaPrices {
    #[serde(default)]
    pub schema_version: u32,
    pub league: String,
    pub last_fetched_utc: Option<DateTime<Utc>>,
    pub divine_in_ex: Option<f64>,
    /// Lowercase item name -> price in Exalted Orbs.
    pub by_name: HashMap<String, f64>,
    /// Lowercase ninja/trade id -> price in Exalted Orbs.
    pub by_id: HashMap<String, f64>,
    /// Optional 7-day percent change by lowercase name.
    pub sparkline_change: HashMap<String, f64>,
    /// Lowercase composite key (`name||base`, `base||variant`, or `name`) -> stash overview price in Exalted Orbs.
    #[serde(default)]
    pub stash_by_key: HashMap<String, f64>,
    /// Optional 7-day percent change for stash overview items keyed identically to `stash_by_key`.
    #[serde(default)]
    pub stash_change: HashMap<String, f64>,
    /// Lowercase item name -> poe.ninja image URL.
    #[serde(default)]
    pub images_by_name: HashMap<String, String>,
    /// Lowercase item id -> poe.ninja image URL.
    #[serde(default)]
    pub images_by_id: HashMap<String, String>,
    /// Public ladder ascendancy share snapshot from `/poe2/api/data/build-index-state`.
    #[serde(default)]
    pub build_meta: Option<BuildMetaSnapshot>,
}

impl NinjaPrices {
    pub fn empty(league: impl Into<String>) -> Self {
        let mut by_id = HashMap::new();
        by_id.insert("exalted".to_string(), 1.0);
        let mut by_name = HashMap::new();
        by_name.insert("exalted orb".to_string(), 1.0);
        Self {
            schema_version: NINJA_SCHEMA_VERSION,
            league: league.into(),
            last_fetched_utc: None,
            divine_in_ex: None,
            by_name,
            by_id,
            sparkline_change: HashMap::new(),
            stash_by_key: HashMap::new(),
            stash_change: HashMap::new(),
            images_by_name: HashMap::new(),
            images_by_id: HashMap::new(),
            build_meta: None,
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

    /// Returns 1 Chaos Orb expressed in Exalted Orbs, when available.
    pub fn chaos_in_ex(&self) -> Option<f64> {
        self.to_ex(1.0, "chaos")
            .filter(|v| v.is_finite() && *v > 0.0)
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

    pub fn lookup_item_image(&self, item: &ParsedItem) -> Option<&str> {
        let base_low = item.base_type.trim().to_ascii_lowercase();
        if let Some(name) = item
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let name_low = name.to_ascii_lowercase();
            if !base_low.is_empty() {
                let comp = format!("{}||{}", name_low, base_low);
                if let Some(url) = self.images_by_name.get(&comp) {
                    return Some(url.as_str());
                }
            }
            if let Some(url) = self.lookup_image(name) {
                return Some(url);
            }
        }
        self.lookup_image(&item.base_type)
    }

    /// Looks up a parsed item across exchange categories, including level-suffixed Uncut Gems.
    pub fn lookup_item_exchange(&self, item: &ParsedItem) -> Option<(f64, Option<f64>)> {
        let base_trim = item.base_type.trim();
        if base_trim.to_ascii_lowercase().starts_with("uncut ") {
            if let Some(lvl) = item.gem_level.or(item.ilvl) {
                let leveled = format!("{} (Level {})", base_trim, lvl);
                if let Some(v) = self.lookup(&leveled) {
                    return Some((v, self.lookup_change_pct(&leveled)));
                }
            }
        }
        if let Some(name) = item
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(v) = self.lookup(name) {
                return Some((v, self.lookup_change_pct(name)));
            }
        }
        self.lookup(base_trim)
            .map(|v| (v, self.lookup_change_pct(base_trim)))
    }

    /// Looks up a Unique or Tablet floor price from poe.ninja stash overviews.
    pub fn lookup_stash_item(&self, item: &ParsedItem) -> Option<(f64, Option<f64>)> {
        let base_low = item.base_type.trim().to_ascii_lowercase();
        if item.rarity == Rarity::Unique {
            if let Some(name) = item
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let name_low = name.to_ascii_lowercase();
                if !base_low.is_empty() {
                    let comp = format!("{}||{}", name_low, base_low);
                    if let Some(&v) = self.stash_by_key.get(&comp) {
                        return Some((v, self.stash_change.get(&comp).copied()));
                    }
                }
                if let Some(&v) = self.stash_by_key.get(&name_low) {
                    return Some((v, self.stash_change.get(&name_low).copied()));
                }
            }
            return None;
        }
        if item.item_class.to_ascii_lowercase().contains("tablet") && !base_low.is_empty() {
            let variant = match item.rarity {
                Rarity::Normal => Some("normal"),
                Rarity::Magic => Some("magic"),
                Rarity::Rare => Some("rare"),
                _ => None,
            };
            if let Some(var) = variant {
                let comp = format!("{}||{}", base_low, var);
                if let Some(&v) = self.stash_by_key.get(&comp) {
                    return Some((v, self.stash_change.get(&comp).copied()));
                }
            }
            if let Some(&v) = self.stash_by_key.get(&base_low) {
                return Some((v, self.stash_change.get(&base_low).copied()));
            }
        }
        None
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
        let mut cached: Self = serde_json::from_str(&raw).ok()?;
        if !cached.league.trim().eq_ignore_ascii_case(league.trim()) {
            return None;
        }
        cached.build_meta = None;
        Some(cached)
    }

    pub fn save_cache(&self, cache_dir: &Path) -> Result<(), NinjaError> {
        fs::create_dir_all(cache_dir)?;
        let path = Self::cache_path(cache_dir, &self.league);
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Loads cached prices or refreshes concurrently from poe.ninja when stale (>30m) or schema outdated.
    pub async fn load_or_refresh(
        client: &reqwest::Client,
        cache_dir: &Path,
        league: &str,
        force_refresh: bool,
    ) -> Self {
        if !force_refresh {
            if let Some(cached) = Self::load_cache(cache_dir, league) {
                if cached.schema_version >= NINJA_SCHEMA_VERSION
                    && !cached.is_stale()
                    && cached.by_name.len() > 5
                    && !cached.images_by_name.is_empty()
                {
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
        let mut ex_handles = Vec::with_capacity(NINJA_CATEGORIES.len());
        for &cat in NINJA_CATEGORIES {
            let client_owned = client.clone();
            let league_owned = league.to_string();
            ex_handles.push(tokio::spawn(async move {
                fetch_ninja_category(&client_owned, &league_owned, cat).await
            }));
        }

        let mut stash_handles = Vec::with_capacity(NINJA_STASH_CATEGORIES.len());
        for &cat in NINJA_STASH_CATEGORIES {
            let client_owned = client.clone();
            let league_owned = league.to_string();
            stash_handles.push(tokio::spawn(async move {
                fetch_ninja_stash_category(&client_owned, &league_owned, cat).await
            }));
        }

        let extract_div_in_ex = |json: &Value| -> Option<f64> {
            let primary = json
                .pointer("/core/primary")
                .and_then(|v| v.as_str())
                .unwrap_or("divine")
                .to_ascii_lowercase();
            if primary == "exalted" {
                json.pointer("/core/rates/divine")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|r| 1.0 / r)
            } else if primary == "chaos" {
                let ex_per_c = json
                    .pointer("/core/rates/exalted")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)?;
                let div_per_c = json
                    .pointer("/core/rates/divine")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)?;
                Some(ex_per_c / div_per_c)
            } else {
                json.pointer("/core/rates/exalted")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)
            }
        };

        let mut ok_count = 0usize;
        let mut divine_in_ex: Option<f64> = None;
        let mut raw_categories: Vec<Value> = Vec::new();
        for h in ex_handles {
            if let Ok(Ok(json)) = h.await {
                ok_count += 1;
                if divine_in_ex.is_none() {
                    divine_in_ex = extract_div_in_ex(&json);
                }
                raw_categories.push(json);
            }
        }

        let mut raw_stash: Vec<Value> = Vec::new();
        for h in stash_handles {
            if let Ok(Ok(json)) = h.await {
                ok_count += 1;
                if divine_in_ex.is_none() {
                    divine_in_ex = extract_div_in_ex(&json);
                }
                raw_stash.push(json);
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
                        id_to_name
                            .entry(id.to_string())
                            .or_insert_with(|| name.to_string());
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

            let core_primary = json
                .pointer("/core/primary")
                .and_then(|v| v.as_str())
                .unwrap_or("divine")
                .to_ascii_lowercase();
            let primary_to_ex = match core_primary.as_str() {
                "exalted" => 1.0,
                "chaos" => json
                    .pointer("/core/rates/exalted")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(1.0),
                _ => div_ex,
            };

            if let Some(lines) = json.get("lines").and_then(|v| v.as_array()) {
                for line in lines {
                    let Some(id) = line.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some(primary_val) = line.get("primaryValue").and_then(|v| v.as_f64())
                    else {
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
                        primary_val * primary_to_ex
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

        // Ingest stash item overviews (Uniques & Precursor Tablets).
        let mut best_stash: HashMap<String, (f64, bool, u64, Option<f64>)> = HashMap::new();
        let insert_best = |map: &mut HashMap<String, (f64, bool, u64, Option<f64>)>,
                           key: String,
                           price_ex: f64,
                           corrupted: bool,
                           listing_count: u64,
                           chg: Option<f64>| {
            let replace = match map.get(&key) {
                None => true,
                Some(&(_, old_corr, old_cnt, _)) => {
                    (old_corr && !corrupted) || (old_corr == corrupted && listing_count > old_cnt)
                }
            };
            if replace {
                map.insert(key, (price_ex, corrupted, listing_count, chg));
            }
        };

        for json in raw_stash {
            let core_primary = json
                .pointer("/core/primary")
                .and_then(|v| v.as_str())
                .unwrap_or("divine")
                .to_ascii_lowercase();
            let stash_primary_to_ex = match core_primary.as_str() {
                "exalted" => 1.0,
                "chaos" => json
                    .pointer("/core/rates/exalted")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(1.0),
                _ => json
                    .pointer("/core/rates/exalted")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(div_ex),
            };

            if let Some(lines) = json.get("lines").and_then(|v| v.as_array()) {
                for line in lines {
                    let Some(primary_val) = line
                        .get("primaryValue")
                        .and_then(|v| v.as_f64())
                        .filter(|v| v.is_finite() && *v > 0.0)
                    else {
                        continue;
                    };
                    let price_ex = primary_val * stash_primary_to_ex;
                    let name_low = line
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    let base_low = line
                        .get("baseType")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    let variant_low = line
                        .get("variant")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    let corrupted = line
                        .get("corrupted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let listing_count = line
                        .get("listingCount")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let chg = line
                        .pointer("/sparkLine/totalChange")
                        .and_then(|v| v.as_f64());

                    if let Some(img) = line
                        .get("icon")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        if !name_low.is_empty() && !base_low.is_empty() {
                            out.images_by_name
                                .entry(format!("{}||{}", name_low, base_low))
                                .or_insert_with(|| img.to_string());
                        }
                        if !name_low.is_empty() {
                            out.images_by_name
                                .entry(name_low.clone())
                                .or_insert_with(|| img.to_string());
                        }
                    }

                    if !variant_low.is_empty() {
                        if !base_low.is_empty() {
                            insert_best(
                                &mut best_stash,
                                format!("{}||{}", base_low, variant_low),
                                price_ex,
                                corrupted,
                                listing_count,
                                chg,
                            );
                        }
                        if !name_low.is_empty() && name_low != base_low {
                            insert_best(
                                &mut best_stash,
                                format!("{}||{}", name_low, variant_low),
                                price_ex,
                                corrupted,
                                listing_count,
                                chg,
                            );
                        }
                    } else if !name_low.is_empty() && !base_low.is_empty() {
                        insert_best(
                            &mut best_stash,
                            format!("{}||{}", name_low, base_low),
                            price_ex,
                            corrupted,
                            listing_count,
                            chg,
                        );
                    }
                    if !name_low.is_empty() {
                        insert_best(
                            &mut best_stash,
                            name_low,
                            price_ex,
                            corrupted,
                            listing_count,
                            chg,
                        );
                    }
                }
            }
        }

        for (key, (price_ex, _, _, chg)) in best_stash {
            out.stash_by_key.insert(key.clone(), price_ex);
            if let Some(c) = chg {
                out.stash_change.insert(key, c);
            }
        }

        if ok_count > 0 {
            out.schema_version = NINJA_SCHEMA_VERSION;
            out.last_fetched_utc = Some(Utc::now());
        }
        Ok(out)
    }
}

/// Parses poe.ninja's public `/poe2/api/data/build-index-state` JSON into ascendancy ladder shares.
pub fn parse_build_index_state(json: &Value, league: &str) -> Option<BuildMetaSnapshot> {
    let builds = json.get("leagueBuilds")?.as_array()?;
    let target_name = league.trim().to_ascii_lowercase();
    let target_slug: String = target_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();

    let entry = builds.iter().find(|b| {
        let ln = b
            .get("leagueName")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let lu = b
            .get("leagueUrl")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        ln == target_name || (!target_slug.is_empty() && lu == target_slug)
    })?;

    let total_characters = entry.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
    if total_characters < 100 {
        return None;
    }
    let stats = entry.get("statistics")?.as_array()?;
    let mut ascendancy_shares = HashMap::new();
    for s in stats {
        let Some(cls) = s
            .get("class")
            .and_then(|v| v.as_str())
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty())
        else {
            continue;
        };
        let Some(pct) = s
            .get("percentage")
            .and_then(|v| v.as_f64())
            .filter(|p| p.is_finite() && *p > 0.0)
        else {
            continue;
        };
        ascendancy_shares.insert(cls, pct);
    }

    if ascendancy_shares.is_empty() {
        None
    } else {
        Some(BuildMetaSnapshot {
            total_characters,
            ascendancy_shares,
        })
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

async fn fetch_ninja_stash_category(
    client: &reqwest::Client,
    league: &str,
    category: &'static str,
) -> Result<Value, NinjaError> {
    let resp = client
        .get(NINJA_STASH_ITEM_URL)
        .query(&[("league", league), ("type", category)])
        .send()
        .await?
        .error_for_status()?;
    Ok(resp.json::<Value>().await?)
}
