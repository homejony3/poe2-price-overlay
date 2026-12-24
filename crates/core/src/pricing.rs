use crate::classifier::{slot_mod_weight, triage_item, ItemRoute, TriageBadge, TriageReport};
use crate::estimate::{estimate, format_price, Confidence, ListingSample, PriceEstimate};
use crate::item::{ParsedItem, Rarity};
use crate::ml::{extract_slot_features, LocalMlModel};
use crate::ninja::NinjaPrices;
use crate::normalizer::{normalize_listing_price, normalize_user_item};
use crate::observations::{KnnPredictor, Observation};
use crate::query::{
    build_query, round_human_breakpoint, FilterRow, SearchConfig, SearchMode,
};
use crate::stats::StatDb;
use crate::trade::{Listing, TradeClient};
use crate::velocity::{apply_velocity_adjustment, VelocitySignal, VelocityTracker};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PriceSource {
    Ninja,
    Trade,
    Knn,
    LocalModel,
}

impl PriceSource {
    pub fn label(self) -> &'static str {
        match self {
            PriceSource::Ninja => "poe.ninja",
            PriceSource::Trade => "PoE2 Trade",
            PriceSource::Knn => "Local KNN",
            PriceSource::LocalModel => "Local Trend",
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
    pub triage: TriageReport,
    pub socketable_value_ex: f64,
    pub velocity: VelocitySignal,
    pub ml_estimate: Option<(f64, f64, f64, usize)>,
    pub used_thin_market_ml: bool,
    pub error: Option<String>,
}

pub struct PriceEngine {
    pub trade: Arc<TradeClient>,
    pub stats: Arc<RwLock<StatDb>>,
    pub ninja: Arc<RwLock<NinjaPrices>>,
    pub knn: Arc<RwLock<KnnPredictor>>,
    pub velocity: Arc<RwLock<VelocityTracker>>,
    pub ml: Arc<RwLock<LocalMlModel>>,
    pub league: String,
    pub search_config: SearchConfig,
    pub thresholds: PriceThresholds,
    pub max_listings: usize,
    pub cache_dir: PathBuf,
    last_user_activity_secs: Arc<AtomicU64>,
}

impl PriceEngine {
    #[allow(clippy::too_many_arguments)]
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
        let data_dir = cache_dir
            .parent()
            .map(|p| p.join("data"))
            .unwrap_or_else(|| cache_dir.join("data"));
        let velocity = VelocityTracker::load(&data_dir);
        let ml = LocalMlModel::train(knn.observations(), velocity.cleared_sales());
        Self {
            trade,
            stats: Arc::new(RwLock::new(stats)),
            ninja: Arc::new(RwLock::new(ninja)),
            knn: Arc::new(RwLock::new(knn)),
            velocity: Arc::new(RwLock::new(velocity)),
            ml: Arc::new(RwLock::new(ml)),
            league,
            search_config,
            thresholds,
            max_listings,
            cache_dir,
            last_user_activity_secs: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn mark_user_activity(&self) {
        let now = Utc::now().timestamp().max(0) as u64;
        self.last_user_activity_secs.store(now, Ordering::Relaxed);
    }

    pub fn seconds_since_user_activity(&self) -> u64 {
        let last = self.last_user_activity_secs.load(Ordering::Relaxed);
        if last == 0 {
            return u64::MAX;
        }
        let now = Utc::now().timestamp().max(0) as u64;
        now.saturating_sub(last)
    }

    pub fn fresh_observation_count(&self, hours: i64) -> usize {
        self.knn
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .fresh_observation_count(hours)
    }

    pub fn current_rate_limit_wait(&self) -> Option<Duration> {
        self.trade.current_rate_limit_wait()
    }

    pub fn observation_count(&self) -> usize {
        self.knn
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .observation_count()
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

    /// Synchronous instant (< 5 ms) price estimate from poe.ninja or the local trend model.
    pub fn predict_instant(&self, item: &ParsedItem, mode: SearchMode) -> PriceResult {
        self.predict_instant_with_config(item, mode, None)
    }

    pub fn predict_instant_with_config(
        &self,
        item: &ParsedItem,
        mode: SearchMode,
        cfg_override: Option<&SearchConfig>,
    ) -> PriceResult {
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let divine_in_ex = ninja_snap.divine_in_ex;
        let triage = triage_item(item);

        if let Some(ninja_res) = self.try_ninja(item, mode, &ninja_snap) {
            return ninja_res;
        }

        let cfg = cfg_override.unwrap_or(&self.search_config);
        let user_norm = normalize_user_item(item, &ninja_snap);
        let (filters, item_stat_vec, pseudos, slot, feat) = {
            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
            let (_q, f) = build_query(item, &db, mode, cfg, None);
            let (sv, ps) = extract_item_features(item, &db);
            let (sl, ft) = extract_slot_features(item, &user_norm, &ps, &db);
            (f, sv, ps, sl, ft)
        };

        let ml_estimate = self
            .ml
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .predict(&self.league, slot, &feat);
        let velocity = self
            .velocity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .velocity_for_item(item, &self.league, &ninja_snap, Utc::now());

        let mut est = if let Some((q25, q50, q75, n)) = ml_estimate.filter(|m| m.3 >= 15) {
            PriceEstimate {
                quick_sell_ex: (q50 * 0.90).max(0.2),
                fair_low_ex: q25,
                list_price_ex: q50,
                high_ex: q75,
                n_raw: n,
                n_used: n,
                confidence: if n >= 50 { Confidence::Medium } else { Confidence::Low },
                confidence_pct: if n >= 50 { 58 } else { 38 },
                stale_count: 0,
                notes: vec![format!("Instant GBDT ML estimate ({} slot samples)", n)],
            }
        } else {
            self.knn
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .predict_instant_gear(item, &item_stat_vec, &pseudos, &self.league, divine_in_ex)
                .0
        };

        apply_velocity_adjustment(&mut est, &velocity);
        if user_norm.socketable_value_ex > 0.0 {
            est.quick_sell_ex += user_norm.socketable_value_ex;
            est.fair_low_ex += user_norm.socketable_value_ex;
            est.list_price_ex += user_norm.socketable_value_ex;
            est.high_ex += user_norm.socketable_value_ex;
        }
        let rec = compute_recommendation(&est, mode, &self.thresholds, divine_in_ex);

        PriceResult {
            item: item.clone(),
            mode,
            source: PriceSource::LocalModel,
            estimate: est,
            knn_estimate: None,
            divine_in_ex,
            listings: Vec::new(),
            filters,
            query_json: None,
            trade_url: None,
            search_total: 0,
            recommendation: rec,
            triage,
            socketable_value_ex: user_norm.socketable_value_ex,
            velocity,
            ml_estimate,
            used_thin_market_ml: false,
            error: None,
        }
    }

    fn try_ninja(
        &self,
        item: &ParsedItem,
        mode: SearchMode,
        ninja_snap: &NinjaPrices,
    ) -> Option<PriceResult> {
        if !item.is_ninja_candidate() {
            return None;
        }
        let divine_in_ex = ninja_snap.divine_in_ex;
        let lookup_name = item.name.as_deref().unwrap_or(&item.base_type);
        let each_ex = ninja_snap
            .lookup(lookup_name)
            .or_else(|| ninja_snap.lookup(&item.base_type))?;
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
        Some(PriceResult {
            item: item.clone(),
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
            triage: triage_item(item),
            socketable_value_ex: 0.0,
            velocity: self
                .velocity
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .velocity_for_item(item, &self.league, ninja_snap, Utc::now()),
            ml_estimate: None,
            used_thin_market_ml: false,
            error: None,
        })
    }

    pub async fn check(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
    ) -> PriceResult {
        self.check_with_config(item, mode, overrides, None).await
    }

    pub async fn check_with_config(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        cfg_override: Option<SearchConfig>,
    ) -> PriceResult {
        self.mark_user_activity();
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cfg = cfg_override.unwrap_or_else(|| self.search_config.clone());
        let triage = triage_item(&item);

        if overrides.is_none() {
            if let Some(ninja_res) = self.try_ninja(&item, mode, &ninja_snap) {
                return ninja_res;
            }
        }

        let mut best = self
            .check_trade(item.clone(), mode, overrides.clone(), &ninja_snap, &cfg)
            .await;

        // Unique two-stage check: surface roll premium if any variable mod rolls in top 20% or 2+ sockets.
        if triage.route == ItemRoute::Unique
            && mode == SearchMode::Standard
            && overrides.is_none()
            && best.error.is_none()
            && best.estimate.n_used > 0
            && self.trade.current_rate_limit_wait().is_none()
        {
            let has_top_roll = item.mods.iter().any(|m| {
                !m.ranges.is_empty()
                    && m.values
                        .first()
                        .zip(m.ranges.first())
                        .is_some_and(|(&v, &(lo, hi))| hi > lo && (v - lo) / (hi - lo) >= 0.80)
            });
            if has_top_roll || item.sockets >= 2 {
                let floor_price = best.estimate.list_price_ex;
                let roll_res = self
                    .check_trade(item.clone(), SearchMode::Narrow, None, &ninja_snap, &cfg)
                    .await;
                if roll_res.error.is_none()
                    && roll_res.estimate.n_used >= 2
                    && roll_res.estimate.list_price_ex >= floor_price * 1.25
                {
                    let mut premium = roll_res;
                    premium.estimate.notes.insert(
                        0,
                        format!(
                            "Top-20% roll premium (base floor: {})",
                            format_price(floor_price, ninja_snap.divine_in_ex)
                        ),
                    );
                    return premium;
                }
            }
        }

        // Iterative relaxation loop (max 2 steps + high-value status expansion, respecting rate limiter).
        if mode == SearchMode::Standard
            && overrides.is_none()
            && item.rarity.is_gear()
            && best.error.is_none()
            && best.estimate.n_used < 5
        {
            // Step 1: CraftingBase implicits-only OR widen roll mins by -12% snapped to breakpoints.
            if self.trade.current_rate_limit_wait().is_none() {
                if triage.route == ItemRoute::CraftingBase
                    && best.estimate.n_used == 0
                    && best.filters.iter().any(|f| f.enabled && f.kind != "implicit")
                {
                    let implicits_only: Vec<FilterRow> = best
                        .filters
                        .iter()
                        .map(|f| {
                            let mut c = f.clone();
                            if c.kind != "implicit" && !c.stat_id.contains("empty_") {
                                c.enabled = false;
                            }
                            c
                        })
                        .collect();
                    let mut base_res = self
                        .check_trade(
                            item.clone(),
                            SearchMode::Standard,
                            Some(implicits_only),
                            &ninja_snap,
                            &cfg,
                        )
                        .await;
                    if base_res.error.is_none() && base_res.estimate.n_used > 0 {
                        base_res
                            .estimate
                            .notes
                            .insert(0, "Exact affix had 0 listings – showing base price".to_string());
                        return base_res;
                    }
                } else {
                    let widened: Vec<FilterRow> = best
                        .filters
                        .iter()
                        .map(|f| {
                            let mut c = f.clone();
                            if c.enabled {
                                if let Some(min_v) = c.min {
                                    let low = c.label.to_ascii_lowercase();
                                    let exact = low.contains("charm slot")
                                        || low.contains("empty ")
                                        || low.contains("to level of ")
                                        || min_v <= 5.0;
                                    if !exact && min_v > 0.0 {
                                        c.min = Some(round_human_breakpoint(min_v, 88.0, false));
                                    }
                                }
                            }
                            c
                        })
                        .collect();
                    let changed = widened != best.filters;
                    if changed {
                        let mut r1 = self
                            .check_trade(
                                item.clone(),
                                SearchMode::Standard,
                                Some(widened),
                                &ninja_snap,
                                &cfg,
                            )
                            .await;
                        if r1.error.is_none() && r1.estimate.n_used > best.estimate.n_used {
                            r1.estimate
                                .notes
                                .insert(0, "Relaxed roll mins (-12%) for more comps".to_string());
                            best = r1;
                        }
                    }
                }
            }

            // Step 2: Drop lowest slot-weighted enabled non-implicit filter.
            if best.estimate.n_used < 5 && self.trade.current_rate_limit_wait().is_none() {
                let enabled_non_imp: Vec<usize> = best
                    .filters
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.enabled && f.kind != "implicit")
                    .map(|(i, _)| i)
                    .collect();
                if enabled_non_imp.len() >= 2 {
                    if let Some(&drop_i) = enabled_non_imp.iter().min_by(|&&a, &&b| {
                        let wa = slot_mod_weight(
                            &item.item_class,
                            &best.filters[a].label,
                            &best.filters[a].stat_id,
                        );
                        let wb = slot_mod_weight(
                            &item.item_class,
                            &best.filters[b].label,
                            &best.filters[b].stat_id,
                        );
                        wa.partial_cmp(&wb).unwrap_or(std::cmp::Ordering::Equal)
                    }) {
                        let mut dropped = best.filters.clone();
                        let dropped_lbl = dropped[drop_i].label.clone();
                        dropped[drop_i].enabled = false;
                        let mut r2 = self
                            .check_trade(
                                item.clone(),
                                SearchMode::Standard,
                                Some(dropped),
                                &ninja_snap,
                                &cfg,
                            )
                            .await;
                        if r2.error.is_none() && r2.estimate.n_used > best.estimate.n_used {
                            r2.estimate
                                .notes
                                .insert(0, format!("Dropped lowest mod: {}", dropped_lbl));
                            best = r2;
                        }
                    }
                }
            }

            // Step 3: High-value fallback expanding Instant Buyout -> Online + Offline ("any").
            let div_ex = ninja_snap.divine_in_ex.unwrap_or(200.0);
            if best.estimate.n_used < 3
                && cfg.listing_status == "securable"
                && (triage.badge == TriageBadge::HighPotential
                    || best.estimate.list_price_ex >= div_ex)
                && self.trade.current_rate_limit_wait().is_none()
            {
                let mut any_cfg = cfg.clone();
                any_cfg.listing_status = "any".to_string();
                let mut r3 = self
                    .check_trade(
                        item.clone(),
                        SearchMode::Standard,
                        None,
                        &ninja_snap,
                        &any_cfg,
                    )
                    .await;
                if r3.error.is_none() && r3.estimate.n_used > best.estimate.n_used {
                    r3.estimate
                        .notes
                        .insert(0, "Expanded status to Online+Offline for scarce high-value item".to_string());
                    best = r3;
                }
            }

            // Final fallback: Broad estimate if still zero matches.
            if best.estimate.n_used == 0 && self.trade.current_rate_limit_wait().is_none() {
                let mut broad = self
                    .check_trade(item, SearchMode::Broad, None, &ninja_snap, &cfg)
                    .await;
                broad
                    .estimate
                    .notes
                    .insert(0, "No exact matches – showing Broad estimate".to_string());
                return broad;
            }
        }

        best
    }

    async fn check_trade(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        ninja_snap: &NinjaPrices,
        cfg: &SearchConfig,
    ) -> PriceResult {
        let divine_in_ex = ninja_snap.divine_in_ex;
        let triage = triage_item(&item);

        let user_norm = normalize_user_item(&item, ninja_snap);
        let (query_json, filters, item_stat_vec, slot, feat) = {
            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
            let (q, f) = build_query(&item, &db, mode, cfg, overrides);
            let (sv, ps) = extract_item_features(&item, &db);
            let (sl, ft) = extract_slot_features(&item, &user_norm, &ps, &db);
            (q, f, sv, sl, ft)
        };

        let ml_estimate = self
            .ml
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .predict(&self.league, slot, &feat);
        let velocity = self
            .velocity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .velocity_for_item(&item, &self.league, ninja_snap, Utc::now());

        let knn_estimate = self
            .knn
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .predict(&item_stat_vec, &item.item_class, &self.league);

        // Single-fetch fast path (10 listings) for Standard/Broad; full depth for Narrow.
        let fetch_limit = match mode {
            SearchMode::Standard | SearchMode::Broad => self.max_listings.min(10).max(1),
            SearchMode::Narrow => self.max_listings,
        };

        match self
            .trade
            .search_and_fetch(&self.league, &query_json, fetch_limit, ninja_snap)
            .await
        {
            Ok((search, mut listings)) => {
                let trade_url = if search.id.is_empty() {
                    None
                } else {
                    Some(TradeClient::trade_url(&self.league, &search.id))
                };

                let now = Utc::now();
                for l in &mut listings {
                    normalize_listing_price(l, ninja_snap);
                }

                let samples: Vec<ListingSample> = listings
                    .iter()
                    .map(|l| ListingSample {
                        price_ex: l.adjusted_price_ex.or(l.price_ex),
                        indexed: l.indexed,
                        account: l.account.clone(),
                        buyout_kind: l.buyout_kind,
                    })
                    .collect();

                let mut est = estimate(&samples, now);
                let mut used_thin_market_ml = false;
                if est.n_used < 3 {
                    if let Some((q25, q50, q75, n)) = ml_estimate.filter(|m| m.3 >= 15) {
                        est = PriceEstimate {
                            quick_sell_ex: (q50 * 0.90).max(0.2),
                            fair_low_ex: q25,
                            list_price_ex: q50,
                            high_ex: q75,
                            n_raw: est.n_raw,
                            n_used: n,
                            confidence: Confidence::Low,
                            confidence_pct: 38,
                            stale_count: est.stale_count,
                            notes: vec![format!(
                                "Model Estimate (Thin Market — {} slot samples)",
                                n
                            )],
                        };
                        used_thin_market_ml = true;
                    }
                }
                apply_velocity_adjustment(&mut est, &velocity);
                if user_norm.socketable_value_ex > 0.0 {
                    est.quick_sell_ex += user_norm.socketable_value_ex;
                    est.fair_low_ex += user_norm.socketable_value_ex;
                    est.list_price_ex += user_norm.socketable_value_ex;
                    est.high_ex += user_norm.socketable_value_ex;
                }
                let rec = compute_recommendation(&est, mode, &self.thresholds, divine_in_ex);

                // Ingest snapshot into delisted-velocity tracker.
                let q_key = format!("{}::{}::{}", self.league, mode.label(), query_json);
                let new_sales = self
                    .velocity
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .ingest_snapshot(&self.league, &q_key, &item.item_class, &listings, now);

                // Record each listing's OWN stats/rarity/corrupted flag for accurate local trends.
                let obs: Vec<Observation> = listings
                    .iter()
                    .filter_map(|l| {
                        let price_ex = l
                            .adjusted_price_ex
                            .or(l.price_ex)
                            .filter(|p| p.is_finite() && *p > 0.0)?;
                        let stats = if l.stat_values.is_empty() {
                            item_stat_vec.clone()
                        } else {
                            l.stat_values.clone()
                        };
                        let base_type = if l.item_summary.type_line.is_empty() {
                            item.base_type.clone()
                        } else {
                            l.item_summary.type_line.clone()
                        };
                        let rarity = if l.item_summary.rarity == Rarity::Unique
                            || item.rarity == Rarity::Unique
                        {
                            Rarity::Unique
                        } else {
                            l.item_summary.rarity
                        };
                        let name = (!l.item_summary.name.is_empty())
                            .then(|| l.item_summary.name.clone())
                            .or_else(|| item.name.clone());
                        Some(Observation {
                            league: self.league.clone(),
                            item_class: item.item_class.clone(),
                            base_type,
                            rarity,
                            ilvl: l.item_summary.ilvl,
                            stats,
                            price_ex,
                            indexed: l.indexed,
                            fetched_at: now,
                            corrupted: l.item_summary.corrupted,
                            name,
                        })
                    })
                    .collect();
                if !obs.is_empty() || !new_sales.is_empty() {
                    if !obs.is_empty() {
                        self.knn.write().unwrap_or_else(|e| e.into_inner()).record(obs);
                    }
                    let obs_snap = self
                        .knn
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .observations()
                        .to_vec();
                    let sales_snap = self
                        .velocity
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .cleared_sales()
                        .to_vec();
                    let retrained = LocalMlModel::train(&obs_snap, &sales_snap);
                    *self.ml.write().unwrap_or_else(|e| e.into_inner()) = retrained;
                }

                listings.truncate(15);

                PriceResult {
                    item,
                    mode,
                    source: if used_thin_market_ml {
                        PriceSource::LocalModel
                    } else {
                        PriceSource::Trade
                    },
                    estimate: est,
                    knn_estimate,
                    divine_in_ex,
                    listings,
                    filters,
                    query_json: Some(query_json),
                    trade_url,
                    search_total: search.total,
                    recommendation: rec,
                    triage,
                    socketable_value_ex: user_norm.socketable_value_ex,
                    velocity,
                    ml_estimate,
                    used_thin_market_ml,
                    error: None,
                }
            }
            Err(err) => {
                let (source, est, rec) = if let Some((knn_ex, n)) = knn_estimate {
                    let e = PriceEstimate {
                        quick_sell_ex: knn_ex * 0.85,
                        fair_low_ex: knn_ex * 0.85,
                        list_price_ex: knn_ex,
                        high_ex: knn_ex * 1.25,
                        n_raw: n,
                        n_used: n,
                        confidence: Confidence::Low,
                        confidence_pct: 30,
                        stale_count: 0,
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
                    triage,
                    socketable_value_ex: user_norm.socketable_value_ex,
                    velocity,
                    ml_estimate,
                    used_thin_market_ml: false,
                    error: Some(err.to_string()),
                }
            }
        }
    }

    /// Seeds the local market trend DB by fetching 10 recent listings across 4 core gear categories + uniques.
    pub async fn sync_market_trends(&self) -> Result<(usize, usize), String> {
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let targets: &[(&str, Value)] = &[
            (
                "Rings",
                json!({
                    "query": {
                        "status": { "option": "online" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "accessory.ring" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Boots",
                json!({
                    "query": {
                        "status": { "option": "online" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "armour.boots" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Bows",
                json!({
                    "query": {
                        "status": { "option": "online" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "weapon.bow" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Body Armours",
                json!({
                    "query": {
                        "status": { "option": "online" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "armour.chest" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Uniques",
                json!({
                    "query": {
                        "status": { "option": "online" },
                        "filters": { "type_filters": { "filters": { "rarity": { "option": "unique" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
        ];

        let mut added_total = 0usize;
        let now = Utc::now();
        for (item_class, q) in targets {
            match self
                .trade
                .search_and_fetch(&self.league, q, 10, &ninja_snap)
                .await
            {
                Ok((_search, listings)) => {
                    let obs: Vec<Observation> = listings
                        .into_iter()
                        .filter_map(|l| {
                            let price_ex = l.price_ex.filter(|p| p.is_finite() && *p > 0.0)?;
                            Some(Observation {
                                league: self.league.clone(),
                                item_class: (*item_class).to_string(),
                                base_type: l.item_summary.type_line,
                                rarity: l.item_summary.rarity,
                                ilvl: l.item_summary.ilvl,
                                stats: l.stat_values,
                                price_ex,
                                indexed: l.indexed,
                                fetched_at: now,
                                corrupted: l.item_summary.corrupted,
                                name: (!l.item_summary.name.is_empty())
                                    .then_some(l.item_summary.name),
                            })
                        })
                        .collect();
                    added_total += obs.len();
                    if !obs.is_empty() {
                        self.knn.write().unwrap_or_else(|e| e.into_inner()).record(obs);
                    }
                }
                Err(e) => {
                    if added_total == 0 {
                        return Err(e.to_string());
                    }
                }
            }
        }
        Ok((added_total, self.observation_count()))
    }

    /// Politely harvests a single 10-listing market slice (yielding immediately to user activity).
    pub async fn harvest_one_slice(&self, slice_idx: usize) -> Result<(usize, usize), String> {
        if self.seconds_since_user_activity() < 25 || self.trade.current_rate_limit_wait().is_some()
        {
            return Ok((0, self.observation_count()));
        }

        const SLICES: &[(&str, &str, bool)] = &[
            ("Rings", "accessory.ring", false),
            ("Amulets", "accessory.amulet", false),
            ("Belts", "accessory.belt", false),
            ("Boots", "armour.boots", false),
            ("Gloves", "armour.gloves", false),
            ("Helmets", "armour.helmet", false),
            ("Body Armours", "armour.chest", false),
            ("Bows", "weapon.bow", false),
            ("Crossbows", "weapon.crossbow", false),
            ("Wands", "weapon.wand", false),
            ("Quarterstaves", "weapon.warstaff", false),
            ("Uniques", "", true),
        ];

        let (item_class, cat, is_unique) = SLICES[slice_idx % SLICES.len()];
        let high_tier_pass = (slice_idx / SLICES.len()) % 2 == 1;

        let q = if is_unique {
            json!({
                "query": {
                    "status": { "option": "online" },
                    "filters": { "type_filters": { "filters": { "rarity": { "option": "unique" } } } }
                },
                "sort": { "indexed": "desc" }
            })
        } else if high_tier_pass {
            json!({
                "query": {
                    "status": { "option": "online" },
                    "filters": {
                        "type_filters": { "filters": { "category": { "option": cat }, "rarity": { "option": "rare" } } },
                        "trade_filters": { "filters": { "price": { "min": 3, "option": "exalted" } } }
                    }
                },
                "sort": { "indexed": "desc" }
            })
        } else {
            json!({
                "query": {
                    "status": { "option": "online" },
                    "filters": { "type_filters": { "filters": { "category": { "option": cat }, "rarity": { "option": "rare" } } } }
                },
                "sort": { "indexed": "desc" }
            })
        };

        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        match self
            .trade
            .search_and_fetch(&self.league, &q, 10, &ninja_snap)
            .await
        {
            Ok((_search, listings)) => {
                let now = Utc::now();
                let obs: Vec<Observation> = listings
                    .into_iter()
                    .filter_map(|l| {
                        let price_ex = l.price_ex.filter(|p| p.is_finite() && *p > 0.0)?;
                        Some(Observation {
                            league: self.league.clone(),
                            item_class: item_class.to_string(),
                            base_type: l.item_summary.type_line,
                            rarity: l.item_summary.rarity,
                            ilvl: l.item_summary.ilvl,
                            stats: l.stat_values,
                            price_ex,
                            indexed: l.indexed,
                            fetched_at: now,
                            corrupted: l.item_summary.corrupted,
                            name: (!l.item_summary.name.is_empty()).then_some(l.item_summary.name),
                        })
                    })
                    .collect();
                let added = obs.len();
                if !obs.is_empty() {
                    self.knn.write().unwrap_or_else(|e| e.into_inner()).record(obs);
                }
                Ok((added, self.observation_count()))
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

pub fn extract_item_features(
    item: &ParsedItem,
    db: &StatDb,
) -> (Vec<(String, f64)>, HashMap<String, f64>) {
    let mut sv = Vec::new();
    for m in &item.mods {
        if let Some(sm) = db.match_mod(m, &item.item_class) {
            if let Some(&v) = sm.values.first() {
                sv.push((sm.id, v));
            }
        }
    }
    if let Some(wp) = &item.weapon_props {
        if let Some(v) = wp.dps() {
            sv.push(("__dps".to_string(), v));
        }
        if let Some(v) = wp.pdps() {
            sv.push(("__pdps".to_string(), v));
        }
        if let Some(v) = wp.edps() {
            sv.push(("__edps".to_string(), v));
        }
    }
    if let Some(ap) = &item.armour_props {
        if let Some(v) = ap.armour {
            sv.push(("__ar".to_string(), v));
        }
        if let Some(v) = ap.evasion {
            sv.push(("__ev".to_string(), v));
        }
        if let Some(v) = ap.energy_shield {
            sv.push(("__es".to_string(), v));
        }
    }
    if let Some(l) = item.ilvl {
        sv.push(("__ilvl".to_string(), l as f64));
    }
    let pseudos = db.pseudo_totals(item);
    (sv, pseudos)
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
