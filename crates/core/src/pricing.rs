use crate::estimate::{estimate, format_price, Confidence, ListingSample, PriceEstimate};
use crate::item::{ParsedItem, Rarity};
use crate::ninja::NinjaPrices;
use crate::observations::{KnnPredictor, Observation};
use crate::query::{build_query, FilterRow, SearchConfig, SearchMode};
use crate::stats::StatDb;
use crate::trade::{Listing, TradeClient};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PriceSource {
    Ninja,
    Trade,
    Knn,
}

impl PriceSource {
    pub fn label(self) -> &'static str {
        match self {
            PriceSource::Ninja => "poe.ninja",
            PriceSource::Trade => "PoE2 Trade",
            PriceSource::Knn => "Local KNN",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PriceThresholds {
    pub vendor_threshold_ex: f64,
    pub narrow_threshold_ex: f64,
}

impl Default for PriceThresholds {
    fn default() -> Self {
        Self {
            vendor_threshold_ex: 1.0,
            narrow_threshold_ex: 5.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PriceResult {
    pub item: ParsedItem,
    pub mode: SearchMode,
    pub source: PriceSource,
    pub estimate: PriceEstimate,
    pub knn_estimate: Option<(f64, usize)>,
    pub divine_in_ex: Option<f64>,
    pub listings: Vec<Listing>,
    pub filters: Vec<FilterRow>,
    pub query_json: Option<Value>,
    pub trade_url: Option<String>,
    pub search_total: usize,
    pub recommendation: String,
    pub error: Option<String>,
}

pub struct PriceEngine {
    pub trade: Arc<TradeClient>,
    pub stats: Arc<RwLock<StatDb>>,
    pub ninja: Arc<RwLock<NinjaPrices>>,
    pub knn: Arc<RwLock<KnnPredictor>>,
    pub league: String,
    pub search_config: SearchConfig,
    pub thresholds: PriceThresholds,
    pub max_listings: usize,
    pub cache_dir: PathBuf,
}

impl PriceEngine {
    pub fn new(
        trade: Arc<TradeClient>,
        stats: StatDb,
        ninja: NinjaPrices,
        knn: KnnPredictor,
        league: String,
        search_config: SearchConfig,
        thresholds: PriceThresholds,
        max_listings: usize,
        cache_dir: PathBuf,
    ) -> Self {
        Self {
            trade,
            stats: Arc::new(RwLock::new(stats)),
            ninja: Arc::new(RwLock::new(ninja)),
            knn: Arc::new(RwLock::new(knn)),
            league,
            search_config,
            thresholds,
            max_listings,
            cache_dir,
        }
    }

    pub fn current_rate_limit_wait(&self) -> Option<Duration> {
        self.trade.current_rate_limit_wait()
    }

    pub async fn refresh_market(&self, force: bool) -> Result<(usize, Option<f64>), String> {
        let new_stats = StatDb::load_or_refresh(self.trade.http(), &self.cache_dir, force)
            .await
            .map_err(|e| format!("Stats refresh failed: {}", e))?;
        let stats_count = new_stats.total_stats;
        *self.stats.write().unwrap_or_else(|e| e.into_inner()) = new_stats;

        let new_ninja =
            NinjaPrices::load_or_refresh(self.trade.http(), &self.cache_dir, &self.league, force)
                .await;
        let div = new_ninja.divine_in_ex;
        *self.ninja.write().unwrap_or_else(|e| e.into_inner()) = new_ninja;
        Ok((stats_count, div))
    }

    pub fn base_types(&self) -> Vec<String> {
        self.stats
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .base_types
            .clone()
    }

    pub async fn check(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
    ) -> PriceResult {
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let divine_in_ex = ninja_snap.divine_in_ex;

        // 1. Try instant poe.ninja lookup for stackables / currency / gems / runes / etc.
        if item.is_ninja_candidate() && overrides.is_none() {
            let lookup_name = item.name.as_deref().unwrap_or(&item.base_type);
            let price_each = ninja_snap
                .lookup(lookup_name)
                .or_else(|| ninja_snap.lookup(&item.base_type));
            if let Some(each_ex) = price_each {
                let stack = item.stack_count() as f64;
                let total_ex = each_ex * stack;
                let mut note = if stack > 1.0 {
                    format!(
                        "{}× {} each",
                        item.stack_count(),
                        format_price(each_ex, divine_in_ex)
                    )
                } else {
                    "poe.ninja exchange rate".to_string()
                };
                if let Some(chg) = ninja_snap.lookup_change_pct(lookup_name) {
                    note.push_str(&format!(" ({:+.1}% 7d)", chg));
                }
                let est = PriceEstimate::from_single(total_ex, note);
                let rec = if total_ex < self.thresholds.vendor_threshold_ex {
                    "Vendor / salvage".to_string()
                } else {
                    format!("List at {}", format_price(total_ex, divine_in_ex))
                };
                return PriceResult {
                    item,
                    mode,
                    source: PriceSource::Ninja,
                    estimate: est,
                    knn_estimate: None,
                    divine_in_ex,
                    listings: Vec::new(),
                    filters: Vec::new(),
                    query_json: None,
                    trade_url: None,
                    search_total: 0,
                    recommendation: rec,
                    error: None,
                };
            }
        }

        let res = self
            .check_trade(item.clone(), mode, overrides.clone(), &ninja_snap)
            .await;

        if mode == SearchMode::Standard
            && overrides.is_none()
            && item.rarity.is_gear()
            && res.error.is_none()
            && res.estimate.n_used == 0
        {
            let mut broad = self
                .check_trade(item, SearchMode::Broad, None, &ninja_snap)
                .await;
            broad
                .estimate
                .notes
                .insert(0, "No exact matches – showing Broad estimate".to_string());
            return broad;
        }

        res
    }

    async fn check_trade(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        ninja_snap: &NinjaPrices,
    ) -> PriceResult {
        let divine_in_ex = ninja_snap.divine_in_ex;

        // 2. Build query and match item stats for KNN.
        let (query_json, filters, item_stat_vec) = {
            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
            let (q, f) = build_query(&item, &db, mode, &self.search_config, overrides);
            let mut sv = Vec::new();
            for m in &item.mods {
                if let Some(sm) = db.match_mod(m, &item.item_class) {
                    if let Some(&v) = sm.values.first() {
                        sv.push((sm.id, v));
                    }
                }
            }
            (q, f, sv)
        };

        let knn_estimate = self
            .knn
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .predict(&item_stat_vec, &item.item_class, &self.league);

        // 3. Query official PoE2 trade API.
        match self
            .trade
            .search_and_fetch(&self.league, &query_json, self.max_listings, &ninja_snap)
            .await
        {
            Ok((search, mut listings)) => {
                let trade_url = if search.id.is_empty() {
                    None
                } else {
                    Some(TradeClient::trade_url(&self.league, &search.id))
                };

                let now = Utc::now();
                let samples: Vec<ListingSample> = listings
                    .iter()
                    .map(|l| ListingSample {
                        price_ex: l.price_ex,
                        indexed: l.indexed,
                        account: l.account.clone(),
                    })
                    .collect();

                let est = estimate(&samples, now);
                let rec = compute_recommendation(&est, mode, &self.thresholds, divine_in_ex);

                // Record fetched listings to observations.jsonl for future KNN estimates.
                if !item.rarity.is_stackable_or_currency() {
                    let obs: Vec<Observation> = listings
                        .iter()
                        .filter_map(|l| {
                            let price_ex = l.price_ex.filter(|p| p.is_finite() && *p > 0.0)?;
                            Some(Observation {
                                league: self.league.clone(),
                                item_class: item.item_class.clone(),
                                base_type: item.base_type.clone(),
                                rarity: item.rarity,
                                ilvl: l.item_summary.ilvl,
                                stats: item_stat_vec.clone(),
                                price_ex,
                                indexed: l.indexed,
                                fetched_at: now,
                            })
                        })
                        .collect();
                    if !obs.is_empty() {
                        self.knn.write().unwrap_or_else(|e| e.into_inner()).record(obs);
                    }
                }

                listings.truncate(15);

                PriceResult {
                    item,
                    mode,
                    source: PriceSource::Trade,
                    estimate: est,
                    knn_estimate,
                    divine_in_ex,
                    listings,
                    filters,
                    query_json: Some(query_json),
                    trade_url,
                    search_total: search.total,
                    recommendation: rec,
                    error: None,
                }
            }
            Err(err) => {
                // Fall back to KNN if we have a local estimate.
                let (source, est, rec) = if let Some((knn_ex, n)) = knn_estimate {
                    let e = PriceEstimate {
                        quick_sell_ex: knn_ex * 0.85,
                        list_price_ex: knn_ex,
                        high_ex: knn_ex * 1.25,
                        n_raw: n,
                        n_used: n,
                        confidence: Confidence::Low,
                        notes: vec![format!("Fallback to local KNN ({} neighbors)", n)],
                    };
                    let r = compute_recommendation(&e, mode, &self.thresholds, divine_in_ex);
                    (PriceSource::Knn, e, r)
                } else {
                    let e = PriceEstimate::empty(0, err.to_string());
                    let r = "Price uncertain – try Broad".to_string();
                    (PriceSource::Trade, e, r)
                };

                PriceResult {
                    item,
                    mode,
                    source,
                    estimate: est,
                    knn_estimate,
                    divine_in_ex,
                    listings: Vec::new(),
                    filters,
                    query_json: Some(query_json),
                    trade_url: None,
                    search_total: 0,
                    recommendation: rec,
                    error: Some(err.to_string()),
                }
            }
        }
    }
}

pub fn compute_recommendation(
    est: &PriceEstimate,
    mode: SearchMode,
    thresholds: &PriceThresholds,
    divine_in_ex: Option<f64>,
) -> String {
    if matches!(est.confidence, Confidence::Low | Confidence::None) {
        return "Price uncertain – try Broad".to_string();
    }
    if est.list_price_ex < thresholds.vendor_threshold_ex {
        return "Vendor / salvage".to_string();
    }
    if est.list_price_ex >= thresholds.narrow_threshold_ex && mode != SearchMode::Narrow {
        return "Worth it – run Narrow search for exact list price".to_string();
    }
    format!("List at {}", format_price(est.list_price_ex, divine_in_ex))
}

/// Checks whether a parsed item is a rare/unique/etc. worth keeping note of its rarity label.
pub fn rarity_label(r: Rarity) -> &'static str {
    match r {
        Rarity::Normal => "Normal",
        Rarity::Magic => "Magic",
        Rarity::Rare => "Rare",
        Rarity::Unique => "Unique",
        Rarity::Currency => "Currency",
        Rarity::Gem => "Gem",
        Rarity::Other => "Other",
    }
}
