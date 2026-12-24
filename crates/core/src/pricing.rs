use crate::classifier::{slot_mod_weight, triage_item, ItemRoute, TriageBadge, TriageReport};
use crate::estimate::{estimate, format_price, Confidence, ListingSample, PriceEstimate};
use crate::item::{ModKind, ParsedItem, Rarity};
use crate::ml::{extract_listing_features, extract_slot_features, LocalMlModel};
use crate::ninja::NinjaPrices;
use crate::normalizer::{normalize_listing_price, normalize_user_item};
use crate::observations::{KnnPredictor, Observation};
use crate::query::{
    build_query, is_discrete_tier_stat, max_useful_ilvl, round_human_breakpoint, FilterRow,
    SearchConfig, SearchMode,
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
        let velocity = self
            .velocity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .velocity_for_item(item, &self.league, &ninja_snap, Utc::now());

        // Instant poe.ninja floor preview for Uniques & rolled Precursor Tablets;
        // intentionally uses PriceSource::LocalModel so live Trade2 still runs.
        if let Some((floor_ex, chg)) = ninja_snap.lookup_stash_item(item) {
            let mut note = "poe.ninja base floor — checking live Trade2...".to_string();
            if let Some(c) = chg {
                note.push_str(&format!(" ({:+.1}% 7d)", c));
            }
            let mut est = PriceEstimate {
                quick_sell_ex: (floor_ex * 0.90).max(0.1),
                fair_low_ex: floor_ex * 0.85,
                list_price_ex: floor_ex,
                high_ex: floor_ex * 1.25,
                n_raw: 1,
                n_used: 1,
                confidence: Confidence::Medium,
                confidence_pct: 60,
                stale_count: 0,
                notes: vec![note],
            };
            apply_velocity_adjustment(&mut est, &velocity);
            if user_norm.socketable_value_ex > 0.0 {
                est.quick_sell_ex += user_norm.socketable_value_ex;
                est.fair_low_ex += user_norm.socketable_value_ex;
                est.list_price_ex += user_norm.socketable_value_ex;
                est.high_ex += user_norm.socketable_value_ex;
            }
            let rec = compute_recommendation(&est, mode, &self.thresholds, divine_in_ex);
            return PriceResult {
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
                ml_estimate: None,
                used_thin_market_ml: false,
                error: None,
            };
        }

        let is_gear_ml = item.rarity.is_gear() && slot != crate::ml::SlotGroup::Other;
        let ml_estimate = if is_gear_ml {
            self.ml
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .predict(&self.league, slot, &feat)
        } else {
            None
        };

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
        } else if is_gear_ml {
            self.knn
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .predict_instant_gear(item, &item_stat_vec, &pseudos, &self.league, divine_in_ex)
                .0
        } else {
            PriceEstimate::empty(0, "Checking live PoE2 Trade...".to_string())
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
        let (each_ex, chg_opt, label) =
            if let Some((ex, chg)) = ninja_snap.lookup_item_exchange(item) {
                (ex, chg, "poe.ninja exchange rate")
            } else if item.rarity == Rarity::Normal
                && item.item_class.to_ascii_lowercase().contains("tablet")
            {
                let (ex, chg) = ninja_snap.lookup_stash_item(item)?;
                (ex, chg, "poe.ninja tablet floor")
            } else {
                return None;
            };
        let stack = item.stack_count() as f64;
        let total_ex = each_ex * stack;
        let mut note = if stack > 1.0 {
            format!(
                "{}× {} each",
                item.stack_count(),
                format_price(each_ex, divine_in_ex)
            )
        } else {
            label.to_string()
        };
        if let Some(chg) = chg_opt {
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

        // Iterative relaxation loop (Step 0 uncap continuous maxes, then relax min/drop/status).
        if mode == SearchMode::Standard
            && overrides.is_none()
            && item.rarity.is_gear()
            && best.error.is_none()
            && best.estimate.n_used < 5
        {
            // Step 0: Clear upper caps on non-discrete stats while keeping discrete tiers pinned.
            if self.trade.current_rate_limit_wait().is_none() {
                let uncapped: Vec<FilterRow> = best
                    .filters
                    .iter()
                    .map(|f| {
                        let mut c = f.clone();
                        if c.enabled && !crate::query::is_discrete_tier_stat(&c.label) {
                            c.max = None;
                        }
                        c
                    })
                    .collect();
                if uncapped != best.filters {
                    let mut r0 = self
                        .check_trade(
                            item.clone(),
                            SearchMode::Standard,
                            Some(uncapped),
                            &ninja_snap,
                            &cfg,
                        )
                        .await;
                    if r0.error.is_none() && r0.estimate.n_used > best.estimate.n_used {
                        r0.estimate
                            .notes
                            .insert(0, "Widened upper roll caps for more comps".to_string());
                        best = r0;
                    }
                }
            }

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
                                        || low.contains("movement speed")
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

        // Fractured-base floor valuation: protect high-tier fractured mods on weak rares.
        if mode == SearchMode::Standard
            && overrides.is_none()
            && item.is_fractured
            && !item.corrupted
            && triage.route == ItemRoute::WearableRare
            && best.error.is_none()
            && self.trade.current_rate_limit_wait().is_none()
        {
            if let Some(frac_floor) = self.check_fractured_base_floor(&item, &ninja_snap, &cfg).await {
                if frac_floor.list_price_ex > best.estimate.list_price_ex * 1.15 {
                    let old_p = format_price(best.estimate.list_price_ex, ninja_snap.divine_in_ex);
                    let new_p = format_price(frac_floor.list_price_ex, ninja_snap.divine_in_ex);
                    best.estimate.quick_sell_ex = frac_floor.quick_sell_ex;
                    best.estimate.fair_low_ex = frac_floor.fair_low_ex;
                    best.estimate.list_price_ex = frac_floor.list_price_ex;
                    best.estimate.high_ex = frac_floor.high_ex;
                    best.estimate.notes.insert(
                        0,
                        format!(
                            "Fractured base value ({}) exceeds wearable comps ({})",
                            new_p, old_p
                        ),
                    );
                    best.recommendation = compute_recommendation(
                        &best.estimate,
                        mode,
                        &self.thresholds,
                        ninja_snap.divine_in_ex,
                    );
                } else if frac_floor.list_price_ex >= 20.0 {
                    best.estimate.notes.push(format!(
                        "Fractured base floor: ~{}",
                        format_price(frac_floor.list_price_ex, ninja_snap.divine_in_ex)
                    ));
                }
            }
        }

        best
    }

    async fn check_fractured_base_floor(
        &self,
        item: &ParsedItem,
        ninja_snap: &NinjaPrices,
        cfg: &SearchConfig,
    ) -> Option<PriceEstimate> {
        let best_frac = item
            .mods
            .iter()
            .filter(|m| {
                m.kind == ModKind::Fractured
                    && (m.tier.is_some_and(|t| t <= 2)
                        || is_discrete_tier_stat(&m.text)
                        || slot_mod_weight(&item.item_class, &m.text, "") >= 85.0)
            })
            .max_by(|a, b| {
                let wa = slot_mod_weight(&item.item_class, &a.text, "");
                let wb = slot_mod_weight(&item.item_class, &b.text, "");
                wa.partial_cmp(&wb).unwrap_or(std::cmp::Ordering::Equal)
            })?;

        let (frac_id, min_val) = {
            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
            let sm = db.match_mod_prefer_explicit(best_frac, &item.item_class, false)?;
            let v = sm.values.first().copied().unwrap_or(0.0);
            let mv = (v > 0.0).then(|| {
                if is_discrete_tier_stat(&best_frac.text) {
                    v.floor()
                } else {
                    round_human_breakpoint(v, 92.0, true)
                }
            });
            (sm.id, mv)
        };
        if !frac_id.starts_with("fractured.") {
            return None;
        }
        let max_ilvl = max_useful_ilvl(&item.item_class);
        let mut type_f = serde_json::Map::new();
        if let Some(ilvl) = item.ilvl {
            if max_ilvl > 1 && ilvl >= max_ilvl.saturating_sub(15) {
                type_f.insert("ilvl".to_string(), json!({ "min": ilvl.min(max_ilvl) }));
            }
        }
        let mut val_obj = serde_json::Map::new();
        if let Some(mv) = min_val {
            val_obj.insert("min".to_string(), json!(mv));
        }
        let status = if cfg.listing_status.trim().is_empty() {
            "securable"
        } else {
            cfg.listing_status.trim()
        };
        let q = json!({
            "query": {
                "status": { "option": status },
                "type": item.base_type,
                "filters": {
                    "type_filters": { "filters": type_f },
                    "misc_filters": { "filters": {
                        "corrupted": { "option": "false" },
                        "fractured_item": { "option": "true" }
                    }},
                    "trade_filters": { "filters": { "collapse": { "option": "true" } } }
                },
                "stats": [{
                    "type": "and",
                    "filters": [{ "id": frac_id, "value": Value::Object(val_obj), "disabled": false }]
                }]
            },
            "sort": { "price": "asc" }
        });
        let (_search, mut listings) = self
            .trade
            .search_and_fetch(&self.league, &q, 6, ninja_snap)
            .await
            .ok()?;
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
                similarity_weight: 1.0,
            })
            .collect();
        let est = estimate(&samples, now);
        (est.n_used >= 2).then_some(est)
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

        let is_gear_ml = item.rarity.is_gear() && slot != crate::ml::SlotGroup::Other;
        let ml_estimate = if is_gear_ml {
            self.ml
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .predict(&self.league, slot, &feat)
        } else {
            None
        };
        let velocity = self
            .velocity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .velocity_for_item(&item, &self.league, ninja_snap, Utc::now());

        let knn_estimate = if item.rarity.is_gear() || item.rarity == Rarity::Unique {
            self.knn
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .predict(&item_stat_vec, &item.item_class, &self.league)
        } else {
            None
        };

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
                    let (sim, diff) = score_listing_similarity(&item, l);
                    l.similarity_score = sim as f32;
                    l.diff_summary = diff;
                }

                let mut samples: Vec<ListingSample> = listings
                    .iter()
                    .map(|l| ListingSample {
                        price_ex: l.adjusted_price_ex.or(l.price_ex),
                        indexed: l.indexed,
                        account: l.account.clone(),
                        buyout_kind: l.buyout_kind,
                        similarity_weight: l.similarity_score as f64,
                    })
                    .collect();

                // Hedonic Residual Comps: adjust each fetched comp by log(g(x_user)) - log(g(x_comp)).
                let mut hedonic_note: Option<String> = None;
                if item.rarity.is_gear() && item.rarity != Rarity::Unique && !listings.is_empty() {
                    let ml_guard = self.ml.read().unwrap_or_else(|e| e.into_inner());
                    if let Some((g_user, n_ml)) = ml_guard.predict_log(&self.league, slot, &feat) {
                        if n_ml >= 40 {
                            let raw_prices: Vec<f64> = {
                                let mut v: Vec<f64> = samples
                                    .iter()
                                    .filter_map(|s| s.price_ex.filter(|p| p.is_finite() && *p > 0.0))
                                    .collect();
                                v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                                v
                            };
                            let raw_med = if raw_prices.is_empty() {
                                0.0
                            } else {
                                raw_prices[raw_prices.len() / 2]
                            };
                            let mut adj_samples = samples.clone();
                            for (l, s) in listings.iter().zip(adj_samples.iter_mut()) {
                                if let Some(p) = s.price_ex.filter(|v| v.is_finite() && *v > 0.0) {
                                    let (_, feat_l) = extract_listing_features(&item.item_class, l);
                                    if let Some((g_l, _)) = ml_guard.predict_log(&self.league, slot, &feat_l) {
                                        let delta = (g_user - g_l).clamp(-0.30, 0.30);
                                        s.price_ex = Some((p * delta.exp()).max(0.1));
                                    }
                                }
                            }
                            if raw_med > 0.0 {
                                samples = adj_samples;
                                hedonic_note = Some(format!("{:.4}", raw_med));
                            }
                        }
                    }
                }

                let mut est = estimate(&samples, now);
                if let Some(raw_str) = hedonic_note {
                    if let Ok(raw_med) = raw_str.parse::<f64>() {
                        if raw_med > 0.0 {
                            let pct_shift = ((est.list_price_ex - raw_med) / raw_med) * 100.0;
                            if pct_shift.abs() >= 8.0 {
                                est.notes.push(format!(
                                    "Hedonic comp-adjusted ({:+.0}% vs raw comps)",
                                    pct_shift
                                ));
                            }
                        }
                    }
                }
                let mut used_thin_market_ml = false;
                let mut used_ninja_floor = false;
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
                    } else if est.n_used == 0 {
                        if let Some((floor_ex, chg)) = ninja_snap.lookup_stash_item(&item) {
                            let mut note =
                                "0 live Trade2 listings — showing poe.ninja floor".to_string();
                            if let Some(c) = chg {
                                note.push_str(&format!(" ({:+.1}% 7d)", c));
                            }
                            est = PriceEstimate::from_single(floor_ex, note);
                            used_ninja_floor = true;
                        }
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
                    } else if used_ninja_floor {
                        PriceSource::Ninja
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
                if let Some((floor_ex, chg)) = ninja_snap
                    .lookup_stash_item(&item)
                    .or_else(|| ninja_snap.lookup_item_exchange(&item))
                {
                    let mut note =
                        "Trade2 unavailable — showing poe.ninja floor".to_string();
                    if let Some(c) = chg {
                        note.push_str(&format!(" ({:+.1}% 7d)", c));
                    }
                    let stack = item.stack_count() as f64;
                    let total_ex = if item.is_ninja_candidate() {
                        floor_ex * stack
                    } else {
                        floor_ex
                    };
                    let mut e = PriceEstimate::from_single(total_ex, note);
                    if user_norm.socketable_value_ex > 0.0 && !item.is_ninja_candidate() {
                        e.quick_sell_ex += user_norm.socketable_value_ex;
                        e.fair_low_ex += user_norm.socketable_value_ex;
                        e.list_price_ex += user_norm.socketable_value_ex;
                        e.high_ex += user_norm.socketable_value_ex;
                    }
                    let r = compute_recommendation(&e, mode, &self.thresholds, divine_in_ex);
                    return PriceResult {
                        item,
                        mode,
                        source: PriceSource::Ninja,
                        estimate: e,
                        knn_estimate,
                        divine_in_ex,
                        listings: Vec::new(),
                        filters,
                        query_json: Some(query_json),
                        trade_url: None,
                        search_total: 0,
                        recommendation: r,
                        triage,
                        socketable_value_ex: user_norm.socketable_value_ex,
                        velocity,
                        ml_estimate,
                        used_thin_market_ml: false,
                        error: None,
                    };
                }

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
fn extract_first_num_str(s: &str) -> Option<f64> {
    let mut started = false;
    let mut buf = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() || (started && ch == '.') {
            started = true;
            buf.push(ch);
        } else if started {
            break;
        }
    }
    buf.parse::<f64>().ok()
}

fn summarize_chase_stats(lines: &[String]) -> (f64, f64, f64, f64, f64, f64, f64, f64, f64, f64) {
    // (skill_lvl, ms, spirit, rarity, speed, crit, chaos_res, ele_res, life, extra_proj)
    let mut skill_lvl: f64 = 0.0;
    let mut ms: f64 = 0.0;
    let mut spirit = 0.0;
    let mut rarity = 0.0;
    let mut speed = 0.0;
    let mut crit = 0.0;
    let mut chaos_res = 0.0;
    let mut ele_res = 0.0;
    let mut life = 0.0;
    let mut proj = 0.0;

    for raw in lines {
        for line in raw.lines() {
            let l = line.trim().to_ascii_lowercase();
            let Some(v) = extract_first_num_str(&l) else {
                continue;
            };
            if l.contains("to level of ") {
                skill_lvl = skill_lvl.max(v);
            } else if l.contains("movement speed") {
                ms = ms.max(v);
            } else if l.contains("to spirit") {
                spirit += v;
            } else if l.contains("rarity of items found") {
                rarity += v;
            } else if l.contains("increased attack speed") || l.contains("increased cast speed") {
                speed += v;
            } else if l.contains("critical") && (l.contains("chance") || l.contains("bonus") || l.contains("multiplier")) {
                crit += v;
            } else if l.contains("to all resistances") {
                ele_res += v * 3.0;
                chaos_res += v;
            } else if l.contains("to all elemental resistances") {
                ele_res += v * 3.0;
            } else if l.contains("to fire and cold") || l.contains("to fire and lightning") || l.contains("to cold and lightning") {
                ele_res += v * 2.0;
            } else if l.contains("to fire and chaos") || l.contains("to cold and chaos") || l.contains("to lightning and chaos") {
                ele_res += v;
                chaos_res += v;
            } else if l.contains("to fire resistance") || l.contains("to cold resistance") || l.contains("to lightning resistance") {
                ele_res += v;
            } else if l.contains("to chaos resistance") {
                chaos_res += v;
            } else if l.contains("to maximum life") && !l.contains('%') {
                life += v;
            } else if l.contains("additional arrow") || l.contains("additional projectile") {
                proj += v;
            }
        }
    }
    (skill_lvl, ms, spirit, rarity, speed, crit, chaos_res, ele_res, life, proj)
}

/// Post-fetch comparable similarity scorer (0 extra API calls).
/// Down-weights listings that carry extra chase mods or far stronger DPS/Def/Res rolls.
pub fn score_listing_similarity(user: &ParsedItem, listing: &Listing) -> (f64, Option<String>) {
    let user_lines: Vec<String> = user.mods.iter().map(|m| m.text.clone()).collect();
    let s = &listing.item_summary;
    let mkt_lines: Vec<String> = if s.explicit_mods.is_empty()
        && s.implicit_mods.is_empty()
        && s.fractured_mods.is_empty()
    {
        s.mods.clone()
    } else {
        s.implicit_mods
            .iter()
            .chain(s.fractured_mods.iter())
            .chain(s.explicit_mods.iter())
            .cloned()
            .collect()
    };

    let (u_sk, u_ms, u_sp, u_iir, u_spd, u_cr, u_ch, u_el, u_li, u_pr) =
        summarize_chase_stats(&user_lines);
    let (m_sk, m_ms, m_sp, m_iir, m_spd, m_cr, m_ch, m_el, m_li, m_pr) =
        summarize_chase_stats(&mkt_lines);

    let mut penalty = 0.0_f64;
    let mut tags: Vec<String> = Vec::new();
    let is_boots = user.item_class.to_ascii_lowercase().contains("boot");

    if m_sk > u_sk + 0.5 {
        penalty += 0.30;
        tags.push(format!("+{} Skills", (m_sk - u_sk).round() as i32));
    }
    if is_boots && m_ms >= u_ms + 5.0 {
        penalty += 0.35;
        tags.push(format!("+{}% MS", (m_ms - u_ms).round() as i32));
    }
    if m_sp >= u_sp + 20.0 {
        penalty += 0.25;
        tags.push(format!("+{} Spirit", (m_sp - u_sp).round() as i32));
    }
    if m_iir >= u_iir + 15.0 {
        penalty += 0.20;
        tags.push(format!("+{}% Rarity", (m_iir - u_iir).round() as i32));
    }
    if m_pr > u_pr + 0.5 {
        penalty += 0.35;
        tags.push("+Proj".to_string());
    }
    if m_spd >= u_spd + 10.0 {
        penalty += 0.20;
        tags.push("+Speed".to_string());
    }
    if m_cr >= u_cr + 15.0 {
        penalty += 0.18;
        tags.push("+Crit".to_string());
    }
    if m_ch >= u_ch + 20.0 {
        penalty += 0.15;
        tags.push(format!("+{}% Chaos", (m_ch - u_ch).round() as i32));
    }

    if let (Some(u_dps), Some(m_dps)) = (
        user.weapon_props.as_ref().and_then(|w| w.dps()),
        s.dps,
    ) {
        if u_dps >= 40.0 {
            let ratio = (m_dps - u_dps) / u_dps;
            if ratio > 0.25 {
                penalty += (ratio * 0.6).min(0.45);
                tags.push(format!("+{:.0} DPS", m_dps - u_dps));
            } else if ratio < -0.25 {
                penalty += (ratio.abs() * 0.5).min(0.35);
                tags.push(format!("{:.0} DPS", m_dps - u_dps));
            }
        }
    }

    if let Some(ref ap) = user.armour_props {
        let u_es = ap.energy_shield.unwrap_or(0.0);
        let m_es = s.es.unwrap_or(0.0);
        let u_ar_ev = ap.armour.unwrap_or(0.0) + ap.evasion.unwrap_or(0.0);
        let m_ar_ev = s.ar.unwrap_or(0.0) + s.ev.unwrap_or(0.0);
        if (u_es >= 60.0 && m_es > u_es * 1.45) || (u_ar_ev >= 120.0 && m_ar_ev > u_ar_ev * 1.45) {
            penalty += 0.20;
            tags.push("+Def".to_string());
        }
    }

    if m_el >= u_el + 40.0 {
        penalty += 0.18;
        tags.push(format!("+{}% Res", (m_el - u_el).round() as i32));
    }
    if m_li >= u_li + 50.0 {
        penalty += 0.15;
        tags.push(format!("+{} Life", (m_li - u_li).round() as i32));
    }
    if s.sockets > user.sockets {
        penalty += 0.20;
        tags.push(format!("+{} sock", s.sockets - user.sockets));
    }

    let sim = (1.0 - penalty).clamp(0.15, 1.0);
    let summary = (!tags.is_empty()).then(|| tags.into_iter().take(2).collect::<Vec<_>>().join(", "));
    (sim, summary)
}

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
