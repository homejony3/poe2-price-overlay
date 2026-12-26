use crate::classifier::{
    detect_item_archetype, mod_offensive_side, slot_mod_weight, triage_item, ItemArchetype,
    ItemRoute, MetaWeightContext, TriageReport,
};
use crate::estimate::{
    estimate, format_price, format_price_market, format_price_short_market, Confidence,
    ListingSample, PriceEstimate,
};
use crate::item::{ModKind, ParsedItem, Rarity};
use crate::ml::{extract_slot_features, LocalMlModel};
use crate::ninja::NinjaPrices;
use crate::normalizer::{normalize_listing_price, normalize_user_item};
use crate::observations::{KnnPredictor, Observation};
use crate::query::{
    build_query_with_meta, is_discrete_tier_stat, max_useful_ilvl, round_human_breakpoint,
    FilterRow, SearchConfig, SearchMode,
};
use crate::ratelimit::RateLimitStatus;
use crate::stats::StatDb;
use crate::trade::{BuyoutKind, Listing, TradeClient, TradeError};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloorSubsetResult {
    pub dropped_label: String,
    pub floor_ex: f64,
    pub median_ex: f64,
    pub n_used: usize,
    pub trade_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloorBracket {
    pub best_floor_ex: f64,
    pub best_dropped_label: String,
    pub best_n_used: usize,
    pub best_trade_url: Option<String>,
    pub subsets_tested: usize,
    pub subsets: Vec<FloorSubsetResult>,
    pub stopped_for_rate_limit: bool,
}

#[derive(Debug, Clone)]
pub struct FloorSubsetCandidate {
    pub dropped_label: String,
    pub filters: Vec<FilterRow>,
}

#[derive(Debug, Clone)]
pub struct PriceResult {
    pub item: ParsedItem,
    pub mode: SearchMode,
    pub source: PriceSource,
    pub estimate: PriceEstimate,
    pub knn_estimate: Option<(f64, usize)>,
    pub divine_in_ex: Option<f64>,
    pub chaos_in_ex: Option<f64>,
    pub listings: Vec<Listing>,
    /// Full normalized fetched listing pool used for 0ms local client-side filtering.
    pub listing_pool: Vec<Listing>,
    /// Exact filter snapshot sent to Trade2 that produced `listing_pool`.
    pub live_filters: Vec<FilterRow>,
    /// True count of `listing_pool` items matching active filters (before display truncation).
    pub pool_matched: usize,
    pub filters: Vec<FilterRow>,
    pub query_json: Option<Value>,
    pub trade_url: Option<String>,
    pub search_total: usize,
    pub search_inexact: bool,
    pub unknown_mods: Vec<String>,
    pub recommendation: String,
    pub triage: TriageReport,
    pub socketable_value_ex: f64,
    pub velocity: VelocitySignal,
    pub ml_estimate: Option<(f64, f64, f64, usize)>,
    pub ml_drivers: Vec<(String, f64)>,
    pub used_thin_market_ml: bool,
    pub fallback_note: Option<String>,
    pub used_offline_fallback: bool,
    pub floor_bracket: Option<FloorBracket>,
    pub ask_comparison: Option<crate::AskComparison>,
    pub error: Option<String>,
}

impl PriceResult {
    pub fn same_listing_currency(&self, other: &Self) -> bool {
        self.query_json
            .as_ref()
            .and_then(crate::trade::listing_currency_option)
            == other
                .query_json
                .as_ref()
                .and_then(crate::trade::listing_currency_option)
    }

    pub fn matches_listing_currency(&self, currency: crate::TradeCurrency) -> bool {
        self.query_json
            .as_ref()
            .and_then(crate::trade::listing_currency_option)
            == currency.option()
    }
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
    trade_currency: RwLock<crate::TradeCurrency>,
    equipped: RwLock<crate::equipped::EquippedUsage>,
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
        let ninja = if ninja.league.trim().eq_ignore_ascii_case(league.trim()) {
            ninja
        } else {
            NinjaPrices::load_cache(&cache_dir, &league)
                .unwrap_or_else(|| NinjaPrices::empty(&league))
        };
        let data_dir = cache_dir
            .parent()
            .map(|p| p.join("data"))
            .unwrap_or_else(|| cache_dir.join("data"));
        let velocity = VelocityTracker::load(&data_dir);
        let ml = LocalMlModel::train(knn.observations(), velocity.cleared_sales());
        let equipped =
            crate::equipped::EquippedUsage::load(&cache_dir, &league, &stats, Utc::now());
        let stats = Arc::new(RwLock::new(stats));
        let trade_currency = RwLock::new(search_config.trade_currency);
        trade.set_listing_stat_db(stats.clone());
        Self {
            trade,
            stats,
            ninja: Arc::new(RwLock::new(ninja)),
            knn: Arc::new(RwLock::new(knn)),
            velocity: Arc::new(RwLock::new(velocity)),
            ml: Arc::new(RwLock::new(ml)),
            league,
            search_config,
            trade_currency,
            equipped: RwLock::new(equipped),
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

    pub fn rate_limit_status(&self) -> (RateLimitStatus, RateLimitStatus) {
        self.trade.rate_limit_status()
    }

    /// Re-evaluates a price result locally against `base.listing_pool` (0ms, 0 API calls).
    pub fn re_estimate_local(
        &self,
        base: &PriceResult,
        filters: &[FilterRow],
        instant_buyout_only: bool,
    ) -> PriceResult {
        let mut filtered = filter_listing_pool(&base.listing_pool, filters, instant_buyout_only);
        let pool_len = base.listing_pool.len();
        let matched_len = filtered.len();
        let now = Utc::now();
        let (usable, dropped_junk) = filter_junk_currency_listings(&filtered);
        let samples: Vec<ListingSample> = usable
            .iter()
            .map(|l| ListingSample {
                price_ex: l.adjusted_price_ex.or(l.price_ex),
                indexed: l.indexed,
                account: l.account.clone(),
                buyout_kind: l.buyout_kind,
                similarity_weight: l.similarity_score as f64,
            })
            .collect();
        let mut est = estimate(&samples, now);
        if dropped_junk > 0 {
            est.notes.push(format!(
                "Ignored {} low barter-currency listing(s)",
                dropped_junk
            ));
        }
        if should_apply_velocity(base.triage.route) {
            apply_velocity_adjustment(&mut est, &base.velocity);
        }
        est.notes.insert(
            0,
            format!(
                "Local filter: {} / {} comps (0 API calls)",
                matched_len, pool_len
            ),
        );
        let rec = compute_recommendation_market(
            &est,
            base.mode,
            &self.thresholds,
            base.divine_in_ex,
            base.chaos_in_ex,
        );
        filtered.truncate(15);

        let mut out = base.clone();
        out.estimate = est;
        out.listings = filtered;
        out.pool_matched = matched_len;
        out.filters = filters.to_vec();
        if filters != base.live_filters || instant_buyout_only {
            out.ask_comparison = None;
        }
        out.recommendation = rec;
        out.used_thin_market_ml = false;
        out.floor_bracket = None;
        if instant_buyout_only {
            out.used_offline_fallback = false;
        }
        out.source = PriceSource::Trade;
        out.error = None;
        out
    }

    pub fn observation_count(&self) -> usize {
        self.knn
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .observation_count()
    }

    pub async fn reload_equipped_samples(&self) -> Result<usize, String> {
        let stats = self.stats.clone();
        let cache_dir = self.cache_dir.clone();
        let league = self.league.clone();
        let samples = tokio::task::spawn_blocking(move || {
            let db = stats.read().unwrap_or_else(|e| e.into_inner());
            crate::equipped::EquippedUsage::load(&cache_dir, &league, &db, Utc::now())
        })
        .await
        .map_err(|error| error.to_string())?;
        let count = samples.qualified_count();
        *self.equipped.write().unwrap_or_else(|e| e.into_inner()) = samples;
        Ok(count)
    }

    pub async fn refresh_market(&self, force: bool) -> Result<(usize, Option<f64>), String> {
        let new_stats = StatDb::load_or_refresh_with_trade(&self.trade, &self.cache_dir, force)
            .await
            .map_err(|e| format!("Stats refresh failed: {}", e))?;
        let stats_count = new_stats.total_stats;
        let cache_dir = self.cache_dir.clone();
        let league = self.league.clone();
        let (new_stats, equipped) = tokio::task::spawn_blocking(move || {
            let equipped =
                crate::equipped::EquippedUsage::load(&cache_dir, &league, &new_stats, Utc::now());
            (new_stats, equipped)
        })
        .await
        .map_err(|e| e.to_string())?;
        *self.stats.write().unwrap_or_else(|e| e.into_inner()) = new_stats;
        *self.equipped.write().unwrap_or_else(|e| e.into_inner()) = equipped;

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
        self.predict_instant_with_filters(item, mode, cfg_override, None)
    }

    pub fn set_trade_currency(&self, currency: crate::TradeCurrency) {
        *self
            .trade_currency
            .write()
            .unwrap_or_else(|e| e.into_inner()) = currency;
    }

    fn default_search_config(&self) -> SearchConfig {
        SearchConfig {
            trade_currency: *self
                .trade_currency
                .read()
                .unwrap_or_else(|e| e.into_inner()),
            ..self.search_config.clone()
        }
    }

    pub fn predict_instant_with_filters(
        &self,
        item: &ParsedItem,
        mode: SearchMode,
        cfg_override: Option<&SearchConfig>,
        overrides: Option<Vec<FilterRow>>,
    ) -> PriceResult {
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let divine_in_ex = ninja_snap.divine_in_ex;
        let chaos_in_ex = ninja_snap.chaos_in_ex();
        let triage = triage_item(item);

        if let Some(ninja_res) = self.try_ninja(item, mode, &ninja_snap) {
            return ninja_res;
        }

        let cfg = cfg_override
            .cloned()
            .unwrap_or_else(|| self.default_search_config());
        let user_norm = normalize_user_item(item, &ninja_snap);
        let meta = self.meta_context_for(item, &ninja_snap);
        let (query_json, filters, unknown_mods, item_stat_vec, pseudos, slot, feat) = {
            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
            let (q, f) = build_query_with_meta(item, &db, mode, &cfg, overrides, Some(&meta));
            let um = crate::query::find_unmatched_mods(item, &db);
            let (sv, ps) = extract_item_features(item, &db);
            let (sl, ft) = extract_slot_features(item, &user_norm, &ps, &db);
            (q, f, um, sv, ps, sl, ft)
        };
        let instant_trade_url = (!item.is_ninja_candidate())
            .then(|| TradeClient::trade_query_url(&self.league, &query_json));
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
            if should_apply_velocity(triage.route) {
                apply_velocity_adjustment(&mut est, &velocity);
            }
            let rec = compute_recommendation_market(
                &est,
                mode,
                &self.thresholds,
                divine_in_ex,
                chaos_in_ex,
            );
            return PriceResult {
                item: item.clone(),
                mode,
                source: PriceSource::LocalModel,
                estimate: est,
                knn_estimate: None,
                divine_in_ex,
                chaos_in_ex,
                listings: Vec::new(),
                listing_pool: Vec::new(),
                live_filters: Vec::new(),
                pool_matched: 0,
                filters,
                query_json: Some(query_json),
                trade_url: instant_trade_url,
                search_total: 0,
                search_inexact: false,
                unknown_mods,
                recommendation: rec,
                triage,
                socketable_value_ex: user_norm.socketable_value_ex,
                velocity,
                ml_estimate: None,
                ml_drivers: Vec::new(),
                used_thin_market_ml: false,
                fallback_note: None,
                used_offline_fallback: false,
                floor_bracket: None,
                ask_comparison: None,
                error: None,
            };
        }

        let is_gear_ml = item.rarity.is_gear() && slot != crate::ml::SlotGroup::Other;
        let (ml_estimate, ml_drivers) = if is_gear_ml {
            let mg = self.ml.read().unwrap_or_else(|e| e.into_inner());
            (
                mg.predict(&self.league, slot, &feat),
                mg.explain(&self.league, slot, &feat),
            )
        } else {
            (None, Vec::new())
        };

        let mut est = if let Some((q25, q50, q75, n)) = ml_estimate.filter(|m| m.3 >= 15) {
            PriceEstimate {
                quick_sell_ex: (q50 * 0.90).max(0.2),
                fair_low_ex: q25,
                list_price_ex: q50,
                high_ex: q75,
                n_raw: n,
                n_used: n,
                confidence: if n >= 50 {
                    Confidence::Medium
                } else {
                    Confidence::Low
                },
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

        if should_apply_velocity(triage.route) {
            apply_velocity_adjustment(&mut est, &velocity);
        }
        let rec =
            compute_recommendation_market(&est, mode, &self.thresholds, divine_in_ex, chaos_in_ex);

        PriceResult {
            item: item.clone(),
            mode,
            source: PriceSource::LocalModel,
            estimate: est,
            knn_estimate: None,
            divine_in_ex,
            chaos_in_ex,
            listings: Vec::new(),
            listing_pool: Vec::new(),
            live_filters: Vec::new(),
            pool_matched: 0,
            filters,
            query_json: Some(query_json),
            trade_url: instant_trade_url,
            search_total: 0,
            search_inexact: false,
            unknown_mods,
            recommendation: rec,
            triage,
            socketable_value_ex: user_norm.socketable_value_ex,
            velocity,
            ml_estimate,
            ml_drivers,
            used_thin_market_ml: false,
            fallback_note: None,
            used_offline_fallback: false,
            floor_bracket: None,
            ask_comparison: None,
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
        let chaos_in_ex = ninja_snap.chaos_in_ex();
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
            format!(
                "List at {}",
                format_price_market(total_ex, divine_in_ex, chaos_in_ex)
            )
        };
        Some(PriceResult {
            item: item.clone(),
            mode,
            source: PriceSource::Ninja,
            estimate: est,
            knn_estimate: None,
            divine_in_ex,
            chaos_in_ex,
            listings: Vec::new(),
            listing_pool: Vec::new(),
            live_filters: Vec::new(),
            pool_matched: 0,
            filters: Vec::new(),
            query_json: None,
            trade_url: None,
            search_total: 0,
            search_inexact: false,
            unknown_mods: Vec::new(),
            recommendation: rec,
            triage: triage_item(item),
            socketable_value_ex: 0.0,
            velocity: self
                .velocity
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .velocity_for_item(item, &self.league, ninja_snap, Utc::now()),
            ml_estimate: None,
            ml_drivers: Vec::new(),
            used_thin_market_ml: false,
            fallback_note: None,
            used_offline_fallback: false,
            floor_bracket: None,
            ask_comparison: None,
            error: None,
        })
    }

    pub async fn check(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
    ) -> PriceResult {
        self.check_market(item, mode, overrides, None, false).await
    }

    pub async fn check_with_config(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        cfg_override: Option<SearchConfig>,
    ) -> PriceResult {
        self.check_market(item, mode, overrides, cfg_override, true)
            .await
    }

    async fn check_market(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        cfg_override: Option<SearchConfig>,
        interactive: bool,
    ) -> PriceResult {
        self.mark_user_activity();
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cfg = cfg_override.unwrap_or_else(|| self.default_search_config());
        let triage = triage_item(&item);
        let overrides = overrides.filter(|rows| !item.is_ninja_candidate() || !rows.is_empty());

        if overrides.is_none() {
            if let Some(ninja_res) = self.try_ninja(&item, mode, &ninja_snap) {
                return ninja_res;
            }
        }

        // Strict 1-search budget per Alt+E:
        // For Uniques with top-20% rolls or 2+ sockets and a known poe.ninja floor,
        // run Narrow directly as the single search; otherwise run the requested mode once.
        let is_unique_std = triage.route == ItemRoute::Unique
            && mode == SearchMode::Standard
            && overrides.is_none();
        let has_top_roll = is_unique_std
            && item.mods.iter().any(|m| {
                !m.ranges.is_empty()
                    && m.values
                        .first()
                        .zip(m.ranges.first())
                        .is_some_and(|(&v, &(lo, hi))| hi > lo && (v - lo) / (hi - lo) >= 0.80)
            });
        let has_extra_sockets = is_unique_std && item.sockets >= 2;
        if has_top_roll || has_extra_sockets {
            if let Some((ninja_floor, _)) = ninja_snap.lookup_stash_item(&item) {
                let mut roll_res = self
                    .check_trade(
                        item.clone(),
                        SearchMode::Narrow,
                        None,
                        &ninja_snap,
                        &cfg,
                        interactive,
                    )
                    .await;
                if roll_res.error.is_none()
                    && roll_res.estimate.n_used >= 2
                    && roll_res.estimate.list_price_ex >= ninja_floor * 1.25
                {
                    roll_res.estimate.notes.insert(
                        0,
                        format!(
                            "Top-20% roll premium (poe.ninja floor: {})",
                            format_price(ninja_floor, ninja_snap.divine_in_ex)
                        ),
                    );
                }
                return roll_res;
            }
        }

        self.check_trade(item, mode, overrides, &ninja_snap, &cfg, interactive)
            .await
    }

    /// Computes relaxed filters for an explicit 1-click "Relax & Retry" search (0 API calls).
    pub fn build_relaxed_filters(
        item: &ParsedItem,
        current: &[FilterRow],
    ) -> Option<Vec<FilterRow>> {
        let triage = triage_item(item);
        if triage.route == ItemRoute::CraftingBase
            && current.iter().any(|f| f.enabled && f.kind != "implicit")
        {
            let implicits_only: Vec<FilterRow> = current
                .iter()
                .map(|f| {
                    let mut c = f.clone();
                    if c.kind != "implicit"
                        && c.kind != "fractured"
                        && !c.stat_id.contains("empty_")
                        && !crate::query::defining_roll(&c)
                    {
                        c.enabled = false;
                    }
                    c
                })
                .collect();
            return (implicits_only != current).then_some(implicits_only);
        }

        let mut relaxed: Vec<FilterRow> = current
            .iter()
            .map(|f| {
                let mut c = f.clone();
                if c.enabled && !crate::query::defining_roll(&c) {
                    if !crate::query::is_discrete_tier_stat(&c.label) {
                        c.max = None;
                    }
                    if let Some(min_v) = c.min {
                        let low = c.label.to_ascii_lowercase();
                        let exact = low.contains("charm slot")
                            || low.contains("empty ")
                            || low.contains("to level of ")
                            || low.contains("movement speed")
                            || min_v <= 5.0;
                        if !exact && min_v > 0.0 {
                            c.min = Some(round_human_breakpoint(min_v, 85.0, false));
                        }
                    }
                    for es in &mut c.extra_stats {
                        if !crate::query::is_discrete_tier_stat(&es.label) {
                            es.max = None;
                        }
                        if let Some(min_v) = es.min {
                            if min_v > 5.0 {
                                es.min = Some(round_human_breakpoint(min_v, 85.0, false));
                            }
                        }
                    }
                }
                c
            })
            .collect();

        let enabled_non_imp: Vec<usize> = relaxed
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.enabled
                    && f.kind != "implicit"
                    && f.kind != "equip"
                    && !crate::query::defining_roll(f)
            })
            .map(|(i, _)| i)
            .collect();
        if current
            .iter()
            .filter(|r| r.enabled && r.kind != "implicit" && r.kind != "equip")
            .count()
            >= 3
        {
            if let Some(&drop_i) = enabled_non_imp.iter().min_by(|&&a, &&b| {
                let wa = slot_mod_weight(&item.item_class, &relaxed[a].label, &relaxed[a].stat_id);
                let wb = slot_mod_weight(&item.item_class, &relaxed[b].label, &relaxed[b].stat_id);
                wa.partial_cmp(&wb).unwrap_or(std::cmp::Ordering::Equal)
            }) {
                relaxed[drop_i].enabled = false;
            }
        }
        (relaxed != current).then_some(relaxed)
    }

    /// Computes relaxed fallback filters (drop non-discrete max caps) and status (`securable` -> `any`).
    pub fn build_thin_market_fallback(
        filters: &[FilterRow],
        cfg: &SearchConfig,
    ) -> Option<(Vec<FilterRow>, SearchConfig, String, bool)> {
        let mut fb_filters: Vec<FilterRow> = filters
            .iter()
            .map(|f| {
                let mut c = f.clone();
                if c.enabled && !crate::query::defining_roll(&c) {
                    if !is_discrete_tier_stat(&c.label) {
                        c.max = None;
                    }
                    for es in &mut c.extra_stats {
                        if !is_discrete_tier_stat(&es.label) {
                            es.max = None;
                        }
                    }
                }
                c
            })
            .collect();
        let mut fb_cfg = cfg.clone();
        let cur_status = cfg.listing_status.trim();
        let widened_offline = cur_status.is_empty() || cur_status.eq_ignore_ascii_case("securable");
        if widened_offline {
            fb_cfg.listing_status = "any".to_string();
            // Avoid dragging months-old dead listings into offline fallback comps.
            if fb_cfg.indexed.is_none() {
                fb_cfg.indexed = Some("2weeks".to_string());
            }
        }
        let dropped_max = fb_filters != filters;
        if !dropped_max && !widened_offline {
            return None;
        }
        let label = match (dropped_max, widened_offline) {
            (true, true) => "Max relaxed + offline",
            (false, true) => "Includes offline",
            (true, false) => "Max caps relaxed",
            (false, false) => unreachable!(),
        };
        // Avoid unused mut warning when dropped_max is false.
        if !dropped_max {
            fb_filters = filters.to_vec();
        }
        Some((fb_filters, fb_cfg, label.to_string(), widened_offline))
    }

    /// Builds up to 3 Leave-One-Out subset candidates ordered weakest-dropped first.
    pub fn build_floor_subsets(
        item: &ParsedItem,
        current: &[FilterRow],
    ) -> Vec<FloorSubsetCandidate> {
        let base_filters: Vec<FilterRow> = current
            .iter()
            .map(|f| {
                let mut c = f.clone();
                if c.enabled && !crate::query::defining_roll(&c) {
                    if !is_discrete_tier_stat(&c.label) {
                        c.max = None;
                    }
                    for es in &mut c.extra_stats {
                        if !is_discrete_tier_stat(&es.label) {
                            es.max = None;
                        }
                    }
                }
                c
            })
            .collect();

        let crafting_base = triage_item(item).route == ItemRoute::CraftingBase;
        let has_valid_rows = |fs: &[FilterRow]| {
            fs.iter().any(|r| r.enabled) || (crafting_base && !item.base_type.is_empty())
        };
        let short_label = |label: &str| -> String {
            let line = label.lines().next().unwrap_or(label).trim();
            if line.chars().count() > 42 {
                let mut s: String = line.chars().take(41).collect();
                s.push('…');
                s
            } else {
                line.to_string()
            }
        };

        let mut droppables: Vec<usize> = base_filters
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.enabled
                    && f.kind != "equip"
                    && f.kind != "implicit"
                    && !crate::query::defining_roll(f)
            })
            .map(|(i, _)| i)
            .collect();
        if droppables.len() < 2 {
            let imps: Vec<usize> = base_filters
                .iter()
                .enumerate()
                .filter(|(_, f)| {
                    f.enabled && f.kind == "implicit" && !crate::query::defining_roll(f)
                })
                .map(|(i, _)| i)
                .collect();
            droppables.extend(imps);
        }

        let mut out = Vec::new();
        if droppables.len() >= 2 {
            droppables.sort_by(|&a, &b| {
                let wa = slot_mod_weight(
                    &item.item_class,
                    &base_filters[a].label,
                    &base_filters[a].stat_id,
                );
                let wb = slot_mod_weight(
                    &item.item_class,
                    &base_filters[b].label,
                    &base_filters[b].stat_id,
                );
                wa.partial_cmp(&wb).unwrap_or(std::cmp::Ordering::Equal)
            });
            for drop_i in droppables.into_iter().take(3) {
                let mut fs = base_filters.clone();
                let lbl = short_label(&fs[drop_i].label);
                fs[drop_i].enabled = false;
                if has_valid_rows(&fs) {
                    out.push(FloorSubsetCandidate {
                        dropped_label: lbl,
                        filters: fs,
                    });
                }
            }
        } else if droppables.len() == 1 {
            let equip_idxs: Vec<usize> = base_filters
                .iter()
                .enumerate()
                .filter(|(_, f)| f.enabled && f.kind == "equip")
                .map(|(i, _)| i)
                .collect();
            if !equip_idxs.is_empty() {
                let drop_i = droppables[0];
                let mut chassis = base_filters.clone();
                let mod_lbl = short_label(&chassis[drop_i].label);
                chassis[drop_i].enabled = false;
                if has_valid_rows(&chassis) {
                    out.push(FloorSubsetCandidate {
                        dropped_label: mod_lbl,
                        filters: chassis,
                    });
                }
                let mut mod_only = base_filters.clone();
                let eq_names: Vec<String> = equip_idxs
                    .iter()
                    .map(|&i| short_label(&mod_only[i].label))
                    .collect();
                for i in equip_idxs {
                    mod_only[i].enabled = false;
                }
                if has_valid_rows(&mod_only) {
                    out.push(FloorSubsetCandidate {
                        dropped_label: eq_names.join(" + "),
                        filters: mod_only,
                    });
                }
            }
        }
        out
    }

    /// Runs user-triggered Leave-One-Out floor bracketing (up to 3 searches, rate-limit gated).
    pub async fn find_floor_bracket(
        &self,
        item: ParsedItem,
        mode: SearchMode,
        current_filters: Vec<FilterRow>,
        cfg_override: Option<SearchConfig>,
    ) -> Result<Option<FloorBracket>, String> {
        let candidates = Self::build_floor_subsets(&item, &current_filters);
        if candidates.is_empty() {
            return Ok(None);
        }
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let meta = self.meta_context_for(&item, &ninja_snap);
        let cfg = cfg_override.unwrap_or_else(|| self.default_search_config());
        let now = Utc::now();

        let mut subsets = Vec::new();
        let mut subsets_tested = 0usize;
        let mut stopped_for_rate_limit = false;

        for (idx, cand) in candidates.into_iter().take(3).enumerate() {
            let need = if idx == 0 { 1 } else { 2 };
            if self.trade.search_spare_tokens() < need || self.trade.fetch_spare_tokens() < need {
                stopped_for_rate_limit = true;
                break;
            }
            let q = {
                let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
                let (q, _) =
                    build_query_with_meta(&item, &db, mode, &cfg, Some(cand.filters), Some(&meta));
                q
            };
            subsets_tested += 1;
            match self
                .trade
                .search_and_fetch_with_ttl(
                    &self.league,
                    &q,
                    10,
                    &ninja_snap,
                    Duration::from_secs(300),
                )
                .await
            {
                Ok((search, mut listings)) => {
                    for l in &mut listings {
                        normalize_listing_price(l, &ninja_snap);
                        let (sim, diff) = score_listing_similarity(&item, l);
                        l.similarity_score = sim as f32;
                        l.diff_summary = diff;
                    }
                    let (usable, _) = filter_junk_currency_listings(&listings);
                    let samples: Vec<ListingSample> = usable
                        .iter()
                        .map(|l| ListingSample {
                            price_ex: l.adjusted_price_ex.or(l.price_ex),
                            indexed: l.indexed,
                            account: l.account.clone(),
                            buyout_kind: l.buyout_kind,
                            similarity_weight: l.similarity_score as f64,
                        })
                        .collect();
                    let sub_est = estimate(&samples, now);
                    if sub_est.n_used >= 2 && sub_est.list_price_ex > 0.0 {
                        let floor_ex = if sub_est.fair_low_ex > 0.0 {
                            sub_est.fair_low_ex.min(sub_est.list_price_ex)
                        } else {
                            sub_est.list_price_ex
                        };
                        let median_ex = sub_est.list_price_ex;
                        let trade_url = (!search.id.is_empty())
                            .then(|| TradeClient::trade_url(&self.league, &search.id));
                        subsets.push(FloorSubsetResult {
                            dropped_label: cand.dropped_label,
                            floor_ex,
                            median_ex,
                            n_used: sub_est.n_used,
                            trade_url,
                        });
                    }
                }
                Err(TradeError::RateLimited(_)) => {
                    stopped_for_rate_limit = true;
                    break;
                }
                Err(_) => continue,
            }
        }

        if subsets.is_empty() {
            return Ok(None);
        }
        subsets.sort_by(|a, b| {
            b.floor_ex
                .partial_cmp(&a.floor_ex)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let best = subsets
            .iter()
            .filter(|s| s.n_used >= 3)
            .max_by(|a, b| {
                a.floor_ex
                    .partial_cmp(&b.floor_ex)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(&subsets[0])
            .clone();

        Ok(Some(FloorBracket {
            best_floor_ex: best.floor_ex,
            best_dropped_label: best.dropped_label,
            best_n_used: best.n_used,
            best_trade_url: best.trade_url,
            subsets_tested,
            subsets,
            stopped_for_rate_limit,
        }))
    }

    /// Runs an explicit on-demand fractured-base floor check (1 search).
    pub async fn check_fractured_floor_only(
        &self,
        item: ParsedItem,
        cfg_override: Option<SearchConfig>,
    ) -> Option<PriceEstimate> {
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cfg = cfg_override.unwrap_or_else(|| self.default_search_config());
        self.check_fractured_base_floor(&item, &ninja_snap, &cfg)
            .await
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
        let mut trade_f = json!({ "collapse": { "option": "true" } });
        if let Some(currency) = cfg.trade_currency.option() {
            trade_f["price"] = json!({ "option": currency });
        }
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
                    "trade_filters": { "filters": trade_f }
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
        interactive: bool,
    ) -> PriceResult {
        let divine_in_ex = ninja_snap.divine_in_ex;
        let chaos_in_ex = ninja_snap.chaos_in_ex();
        let triage = triage_item(&item);

        let user_norm = normalize_user_item(&item, ninja_snap);
        let meta = self.meta_context_for(&item, ninja_snap);
        let has_overrides = overrides.is_some();
        let (mut query_json, mut filters, unknown_mods, item_stat_vec, slot, feat) = {
            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
            let (q, f) = build_query_with_meta(&item, &db, mode, cfg, overrides, Some(&meta));
            let um = crate::query::find_unmatched_mods(&item, &db);
            let (sv, ps) = extract_item_features(&item, &db);
            let (sl, ft) = extract_slot_features(&item, &user_norm, &ps, &db);
            (q, f, um, sv, sl, ft)
        };

        let is_gear_ml = item.rarity.is_gear() && slot != crate::ml::SlotGroup::Other;
        let (ml_estimate, ml_drivers) = if is_gear_ml {
            let mg = self.ml.read().unwrap_or_else(|e| e.into_inner());
            (
                mg.predict(&self.league, slot, &feat),
                mg.explain(&self.league, slot, &feat),
            )
        } else {
            (None, Vec::new())
        };
        let velocity = self
            .velocity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .velocity_for_item(&item, &self.league, ninja_snap, Utc::now());

        let knn_estimate = if item.rarity.is_gear() || item.rarity == Rarity::Unique {
            self.knn.read().unwrap_or_else(|e| e.into_inner()).predict(
                &item_stat_vec,
                &item.item_class,
                &self.league,
            )
        } else {
            None
        };

        // The first page always costs at most one fetch.
        let fetch_limit = 10;

        // Cache crafting bases and uniques longer (45m); rares stay at 5m.
        let cache_ttl = if !has_overrides
            && matches!(triage.route, ItemRoute::CraftingBase | ItemRoute::Unique)
        {
            crate::trade::CACHE_TTL_LONG
        } else {
            Duration::from_secs(300)
        };

        match self
            .trade
            .search_market(
                &self.league,
                &query_json,
                fetch_limit,
                interactive,
                ninja_snap,
                cache_ttl,
            )
            .await
        {
            Ok((fresh_ids, mut listings, mut search)) => {
                let mut trade_url = if search.id.is_empty() {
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

                let (usable, dropped_junk) = filter_junk_currency_listings(&listings);
                let samples: Vec<ListingSample> = usable
                    .iter()
                    .map(|l| ListingSample {
                        price_ex: l.adjusted_price_ex.or(l.price_ex),
                        indexed: l.indexed,
                        account: l.account.clone(),
                        buyout_kind: l.buyout_kind,
                        similarity_weight: l.similarity_score as f64,
                    })
                    .collect();

                let mut est = estimate(&samples, now);
                let ranking_note = match (meta.equipped_sample_count, meta.stat_price_lift.len()) {
                    (0, 0) => None,
                    (count, 0) => Some(format!("Filter ranking includes {count} imported equipped items in this slot")),
                    (0, signals) => Some(format!("Filter ranking includes {signals} comparable market signals")),
                    (count, signals) => Some(format!("Filter ranking uses {count} imported equipped items and {signals} comparable market signals")),
                };
                if dropped_junk > 0 {
                    est.notes.push(format!(
                        "Ignored {} low barter-currency listing(s)",
                        dropped_junk
                    ));
                }

                // Smart thin-market auto-fallback (at most once, rate-limit gated).
                let mut fallback_note: Option<String> = None;
                let mut used_offline_fallback = false;
                let protected_rolls = !crate::unique_roll_filters(&item, &filters).is_empty();
                if (item.rarity.is_gear() || item.rarity == Rarity::Unique)
                    && est.n_used < 3
                    && self.trade.search_spare_tokens() >= 2
                    && self.trade.fetch_spare_tokens() >= 2
                {
                    if let Some((mut fb_filters, fb_cfg, mut fb_label, widened_offline)) =
                        Self::build_thin_market_fallback(&filters, cfg).filter(
                            |(_, _, _, widened_offline)| {
                                !(protected_rolls || has_overrides) || *widened_offline
                            },
                        )
                    {
                        if protected_rolls || has_overrides {
                            fb_filters.clone_from(&filters);
                            fb_label = "Includes offline".into();
                        }
                        let fb_query = {
                            let db = self.stats.read().unwrap_or_else(|e| e.into_inner());
                            let (q, _) = build_query_with_meta(
                                &item,
                                &db,
                                mode,
                                &fb_cfg,
                                Some(fb_filters.clone()),
                                Some(&meta),
                            );
                            q
                        };
                        if let Ok((fb_search, mut fb_listings)) = self
                            .trade
                            .search_and_fetch_with_ttl(
                                &self.league,
                                &fb_query,
                                fetch_limit,
                                ninja_snap,
                                cache_ttl,
                            )
                            .await
                        {
                            for l in &mut fb_listings {
                                normalize_listing_price(l, ninja_snap);
                                let (sim, diff) = score_listing_similarity(&item, l);
                                l.similarity_score = sim as f32;
                                l.diff_summary = diff;
                            }
                            let mut seen: std::collections::HashSet<String> = listings
                                .iter()
                                .filter(|l| !l.listing_id.is_empty())
                                .map(|l| l.listing_id.clone())
                                .collect();
                            let mut merged = listings.clone();
                            for l in fb_listings {
                                if l.listing_id.is_empty() || seen.insert(l.listing_id.clone()) {
                                    merged.push(l);
                                }
                            }
                            let (fb_usable, fb_dropped_junk) =
                                filter_junk_currency_listings(&merged);
                            let fb_samples: Vec<ListingSample> = fb_usable
                                .iter()
                                .map(|l| ListingSample {
                                    price_ex: l.adjusted_price_ex.or(l.price_ex),
                                    indexed: l.indexed,
                                    account: l.account.clone(),
                                    buyout_kind: l.buyout_kind,
                                    similarity_weight: l.similarity_score as f64,
                                })
                                .collect();
                            let mut fb_est = estimate(&fb_samples, now);
                            if fb_dropped_junk > 0 {
                                fb_est.notes.push(format!(
                                    "Ignored {} low barter-currency listing(s)",
                                    fb_dropped_junk
                                ));
                            }
                            if fb_est.n_used > est.n_used {
                                let init_n = est.n_used;
                                if widened_offline {
                                    if fb_est.confidence == Confidence::High {
                                        fb_est.confidence = Confidence::Medium;
                                    }
                                    fb_est.confidence_pct = fb_est.confidence_pct.min(68);
                                }
                                fb_est.notes.insert(
                                    0,
                                    format!(
                                        "Auto-fallback ({}): {} comps (initial: {})",
                                        fb_label, fb_est.n_used, init_n
                                    ),
                                );
                                est = fb_est;
                                listings = merged;
                                filters = fb_filters;
                                query_json = fb_query;
                                if !fb_search.id.is_empty() {
                                    trade_url =
                                        Some(TradeClient::trade_url(&self.league, &fb_search.id));
                                }
                                search = fb_search;
                                fallback_note = Some(fb_label);
                                used_offline_fallback = widened_offline;
                            }
                        }
                    }
                }
                let used_thin_market_ml = false;
                let mut used_ninja_floor = false;
                if est.n_used == 0 {
                    if let Some((floor_ex, chg)) = ninja_snap.lookup_stash_item(&item) {
                        let mut note =
                            "0 live Trade2 listings — showing poe.ninja floor".to_string();
                        if let Some(c) = chg {
                            note.push_str(&format!(" ({:+.1}% 7d)", c));
                        }
                        est = low_confidence_floor_estimate(floor_ex, note);
                        used_ninja_floor = true;
                    }
                }
                if should_apply_velocity(triage.route) {
                    apply_velocity_adjustment(&mut est, &velocity);
                }
                let rec = compute_recommendation_market(
                    &est,
                    mode,
                    &self.thresholds,
                    divine_in_ex,
                    chaos_in_ex,
                );

                if let Some(note) = ranking_note.filter(|_| !has_overrides) {
                    est.notes.push(note);
                }
                let ask_comparison = if interactive && fallback_note.is_none() && !used_ninja_floor
                {
                    let key =
                        crate::validation::history_key(&self.league, &item, mode, &query_json);
                    let (usable, _) = filter_junk_currency_listings(&listings);
                    self.trade
                        .ask_validation
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .observe(key, now, &usable, &fresh_ids, &est)
                } else {
                    None
                };

                // Ingest snapshot into delisted-velocity tracker.
                let q_key = format!("{}::{}::{}", self.league, mode.label(), query_json);
                let new_sales = self
                    .velocity
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .ingest_snapshot(&self.league, &q_key, &item.item_class, &listings, now);

                let added = self.record_fresh_asks(&item.item_class, &listings, &fresh_ids, now);
                if added > 0 || !new_sales.is_empty() {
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

                let listing_pool = listings.clone();
                let pool_matched = listing_pool.len();
                let live_filters = filters.clone();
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
                    chaos_in_ex,
                    listings,
                    listing_pool,
                    live_filters,
                    pool_matched,
                    filters,
                    query_json: Some(query_json.clone()),
                    trade_url: trade_url
                        .or_else(|| Some(TradeClient::trade_query_url(&self.league, &query_json))),
                    search_total: search.total,
                    search_inexact: search.inexact,
                    unknown_mods,
                    recommendation: rec,
                    triage,
                    socketable_value_ex: user_norm.socketable_value_ex,
                    velocity,
                    ml_estimate,
                    ml_drivers,
                    used_thin_market_ml,
                    fallback_note,
                    used_offline_fallback,
                    floor_bracket: None,
                    ask_comparison,
                    error: None,
                }
            }
            Err(err) => {
                if let Some((floor_ex, chg)) = ninja_snap
                    .lookup_stash_item(&item)
                    .or_else(|| ninja_snap.lookup_item_exchange(&item))
                {
                    let mut note = "Trade2 unavailable — showing poe.ninja floor".to_string();
                    if let Some(c) = chg {
                        note.push_str(&format!(" ({:+.1}% 7d)", c));
                    }
                    let stack = item.stack_count() as f64;
                    let total_ex = if item.is_ninja_candidate() {
                        floor_ex * stack
                    } else {
                        floor_ex
                    };
                    let e = if item.is_ninja_candidate() {
                        PriceEstimate::from_single(total_ex, note)
                    } else {
                        low_confidence_floor_estimate(total_ex, note)
                    };
                    let r = compute_recommendation_market(
                        &e,
                        mode,
                        &self.thresholds,
                        divine_in_ex,
                        chaos_in_ex,
                    );
                    return PriceResult {
                        item,
                        mode,
                        source: PriceSource::Ninja,
                        estimate: e,
                        knn_estimate,
                        divine_in_ex,
                        chaos_in_ex,
                        listings: Vec::new(),
                        listing_pool: Vec::new(),
                        live_filters: Vec::new(),
                        pool_matched: 0,
                        filters,
                        query_json: Some(query_json.clone()),
                        trade_url: Some(TradeClient::trade_query_url(&self.league, &query_json)),
                        search_total: 0,
                        search_inexact: false,
                        unknown_mods: unknown_mods.clone(),
                        recommendation: r,
                        triage,
                        socketable_value_ex: user_norm.socketable_value_ex,
                        velocity,
                        ml_estimate,
                        ml_drivers: ml_drivers.clone(),
                        used_thin_market_ml: false,
                        fallback_note: None,
                        used_offline_fallback: false,
                        floor_bracket: None,
                        ask_comparison: None,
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
                    let r = compute_recommendation_market(
                        &e,
                        mode,
                        &self.thresholds,
                        divine_in_ex,
                        chaos_in_ex,
                    );
                    (PriceSource::Knn, e, r)
                } else {
                    let e = PriceEstimate::empty(0, err.to_string());
                    let r = compute_recommendation_market(
                        &e,
                        mode,
                        &self.thresholds,
                        divine_in_ex,
                        chaos_in_ex,
                    );
                    (PriceSource::Trade, e, r)
                };

                PriceResult {
                    item,
                    mode,
                    source,
                    estimate: est,
                    knn_estimate,
                    divine_in_ex,
                    chaos_in_ex,
                    listings: Vec::new(),
                    listing_pool: Vec::new(),
                    live_filters: Vec::new(),
                    pool_matched: 0,
                    filters,
                    query_json: Some(query_json.clone()),
                    trade_url: Some(TradeClient::trade_query_url(&self.league, &query_json)),
                    search_total: 0,
                    search_inexact: false,
                    unknown_mods,
                    recommendation: rec,
                    triage,
                    socketable_value_ex: user_norm.socketable_value_ex,
                    velocity,
                    ml_estimate,
                    ml_drivers,
                    used_thin_market_ml: false,
                    fallback_note: None,
                    used_offline_fallback: false,
                    floor_bracket: None,
                    ask_comparison: None,
                    error: Some(err.to_string()),
                }
            }
        }
    }

    /// Seeds the local market trend DB by fetching 10 recent Instant Buyout listings across 4 core gear categories + uniques.
    pub async fn sync_market_trends(&self) -> Result<(usize, usize), String> {
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let targets: &[(&str, Value)] = &[
            (
                "Rings",
                json!({
                    "query": {
                        "status": { "option": "securable" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "accessory.ring" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Boots",
                json!({
                    "query": {
                        "status": { "option": "securable" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "armour.boots" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Bows",
                json!({
                    "query": {
                        "status": { "option": "securable" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "weapon.bow" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Body Armours",
                json!({
                    "query": {
                        "status": { "option": "securable" },
                        "filters": { "type_filters": { "filters": { "category": { "option": "armour.chest" }, "rarity": { "option": "rare" } } } }
                    },
                    "sort": { "indexed": "desc" }
                }),
            ),
            (
                "Uniques",
                json!({
                    "query": {
                        "status": { "option": "securable" },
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
                .search_market(
                    &self.league,
                    q,
                    10,
                    false,
                    &ninja_snap,
                    Duration::from_secs(300),
                )
                .await
            {
                Ok((fresh, mut listings, _)) => {
                    for l in &mut listings {
                        normalize_listing_price(l, &ninja_snap);
                    }
                    added_total += self.record_fresh_asks(item_class, &listings, &fresh, now);
                }
                Err(e) => {
                    if added_total == 0 {
                        return Err(e.to_string());
                    }
                }
            }
        }
        if added_total > 0 {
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
        Ok((added_total, self.observation_count()))
    }

    /// True when signed in with POESESSID, idle >= 25s, under daily cap, and spare tokens allow polite harvesting.
    pub fn can_background_harvest(&self) -> bool {
        if !self.trade.has_poesessid() {
            return false;
        }
        if self.seconds_since_user_activity() < 25 {
            return false;
        }
        if self.fresh_observation_count(24) >= 2_500 {
            return false;
        }
        let (search_st, fetch_st) = self.trade.rate_limit_status();
        let search_ok = matches!(
            search_st,
            RateLimitStatus::Ready { spare_tokens, max_tokens }
                if spare_tokens >= 3 || (max_tokens == 1 && spare_tokens >= 1)
        );
        let fetch_ok = matches!(
            fetch_st,
            RateLimitStatus::Ready { spare_tokens, max_tokens }
                if spare_tokens >= 2 || (max_tokens == 1 && spare_tokens >= 1)
        );
        search_ok && fetch_ok
    }

    fn record_fresh_asks(
        &self,
        item_class: &str,
        listings: &[Listing],
        fresh_ids: &std::collections::HashSet<String>,
        now: chrono::DateTime<Utc>,
    ) -> usize {
        let obs = listings
            .iter()
            .filter_map(|listing| {
                let summary = &listing.item_summary;
                if listing.listing_id.is_empty()
                    || !fresh_ids.contains(&listing.listing_id)
                    || summary.type_line.is_empty()
                    || listing.stat_values.is_empty()
                    || !listing
                        .indexed
                        .is_some_and(|at| at <= now && now - at <= chrono::Duration::days(14))
                {
                    return None;
                }
                let price_ex = listing.price_ex.filter(|p| p.is_finite() && *p > 0.0)?;
                if crate::trade::is_junk_currency(&listing.currency) && price_ex <= 2.5 {
                    return None;
                }
                let key = |value: &str| {
                    crate::observations::fingerprint(
                        format!("{}\0{}", self.league.to_ascii_lowercase(), value).as_bytes(),
                    )
                };
                let seller = listing.account.trim().to_ascii_lowercase();
                Some(Observation {
                    listing_key: Some(key(&listing.listing_id)),
                    seller_key: (!seller.is_empty()).then(|| key(&seller)),
                    league: self.league.clone(),
                    item_class: item_class.into(),
                    base_type: summary.type_line.clone(),
                    rarity: summary.rarity,
                    ilvl: summary.ilvl,
                    stats: listing.stat_values.clone(),
                    price_ex,
                    indexed: listing.indexed,
                    fetched_at: now,
                    corrupted: summary.corrupted,
                    name: (summary.rarity == Rarity::Unique && !summary.name.is_empty())
                        .then(|| summary.name.clone()),
                })
            })
            .collect();
        self.knn
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .record(obs)
    }

    fn meta_context_for(&self, item: &ParsedItem, _ninja_snap: &NinjaPrices) -> MetaWeightContext {
        let ids = {
            let stats = self.stats.read().unwrap_or_else(|e| e.into_inner());
            item.mods
                .iter()
                .flat_map(|m| stats.match_mod_all_prefer_explicit(m, &item.item_class, true))
                .map(|(value, _, _)| value.id)
                .collect()
        };
        let knn = self.knn.read().unwrap_or_else(|e| e.into_inner());
        let stat_price_lift = knn.comparable_premiums(&self.league, item, &ids, Utc::now());
        let (equipped_sample_count, equipped_stat_bonus) = self
            .equipped
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .bonuses(&item.item_class);
        MetaWeightContext {
            stat_price_lift,
            equipped_stat_bonus,
            equipped_sample_count,
            ..MetaWeightContext::default()
        }
    }

    /// Politely harvests a single 10-listing Instant Buyout slice (yielding immediately to user activity).
    pub async fn harvest_one_slice(&self, slice_idx: usize) -> Result<(usize, usize), String> {
        if !self.can_background_harvest() {
            return Ok((0, self.observation_count()));
        }

        let (item_class, is_price_sorted, q) = build_harvest_slice_query(slice_idx);
        let ninja_snap = self.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        match self
            .trade
            .search_market(
                &self.league,
                &q,
                10,
                false,
                &ninja_snap,
                Duration::from_secs(300),
            )
            .await
        {
            Ok((fresh, mut listings, _)) => {
                let now = Utc::now();
                for l in &mut listings {
                    normalize_listing_price(l, &ninja_snap);
                }
                let new_sales = if is_price_sorted {
                    let q_key = format!("harvest::{}::{}::price_asc", self.league, item_class);
                    self.velocity
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .ingest_snapshot(&self.league, &q_key, item_class, &listings, now)
                } else {
                    Vec::new()
                };
                let added = self.record_fresh_asks(item_class, &listings, &fresh, now);
                if !new_sales.is_empty() || (added > 0 && slice_idx.is_multiple_of(3)) {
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
                Ok((added, self.observation_count()))
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Builds one background-harvest Trade2 query using Instant Buyout (`securable`) listings.
/// Returns `(item_class, is_price_sorted, query_json)`.
/// - Pass 0 (`indexed: desc`): fresh diverse buyouts for KNN + ML training (never fed into disappearance inference).
/// - Pass 1 (`price: asc`, `min: 5 ex`): price-ordered buyout floor suitable for `VelocityTracker::ingest_snapshot`.
pub fn build_harvest_slice_query(slice_idx: usize) -> (&'static str, bool, Value) {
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
        ("Two Hand Swords", "weapon.twosword", false),
        ("Two Hand Maces", "weapon.twomace", false),
        ("Uniques", "", true),
    ];

    let (item_class, cat, is_unique) = SLICES[slice_idx % SLICES.len()];
    let price_sorted_pass = (slice_idx / SLICES.len()) % 2 == 1;

    let q = if is_unique {
        if price_sorted_pass {
            json!({
                "query": {
                    "status": { "option": "securable" },
                    "filters": {
                        "type_filters": { "filters": { "rarity": { "option": "unique" } } },
                        "trade_filters": { "filters": { "price": { "min": 5, "option": "exalted" } } }
                    }
                },
                "sort": { "price": "asc" }
            })
        } else {
            json!({
                "query": {
                    "status": { "option": "securable" },
                    "filters": { "type_filters": { "filters": { "rarity": { "option": "unique" } } } }
                },
                "sort": { "indexed": "desc" }
            })
        }
    } else if price_sorted_pass {
        json!({
            "query": {
                "status": { "option": "securable" },
                "filters": {
                    "type_filters": { "filters": { "category": { "option": cat }, "rarity": { "option": "rare" } } },
                    "trade_filters": { "filters": { "price": { "min": 5, "option": "exalted" } } }
                }
            },
            "sort": { "price": "asc" }
        })
    } else {
        json!({
            "query": {
                "status": { "option": "securable" },
                "filters": { "type_filters": { "filters": { "category": { "option": cat }, "rarity": { "option": "rare" } } } }
            },
            "sort": { "indexed": "desc" }
        })
    };

    (item_class, price_sorted_pass, q)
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
    if let Some(sp) = item.spirit {
        sv.push(("__spirit".to_string(), item.q20_spirit().unwrap_or(sp)));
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
    compute_recommendation_market(est, mode, thresholds, divine_in_ex, None)
}

pub fn compute_recommendation_market(
    est: &PriceEstimate,
    mode: SearchMode,
    thresholds: &PriceThresholds,
    divine_in_ex: Option<f64>,
    chaos_in_ex: Option<f64>,
) -> String {
    if est.n_used == 0 || est.confidence == Confidence::None {
        return "Too few listings (0) — cannot price definitively. Try Relax & Retry, Broad, or Trade ↗"
            .to_string();
    }
    if est.n_used < 3 && est.confidence == Confidence::Low {
        return format!(
            "Sample too low ({} listing{}) — cannot price definitively. Try Relax & Retry or Broad",
            est.n_used,
            if est.n_used == 1 { "" } else { "s" }
        );
    }
    if est.confidence == Confidence::Low {
        return "Low confidence — wide spread or thin market. Verify in Compare or try Broad"
            .to_string();
    }
    if est.list_price_ex < thresholds.vendor_threshold_ex {
        return "Vendor / salvage".to_string();
    }
    if est.list_price_ex >= thresholds.narrow_threshold_ex && mode != SearchMode::Narrow {
        return format!(
            "Worth it (~{}) – run Narrow search for exact list price",
            format_price_short_market(est.list_price_ex, divine_in_ex, chaos_in_ex)
        );
    }
    format!(
        "List at {}",
        format_price_market(est.list_price_ex, divine_in_ex, chaos_in_ex)
    )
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

fn player_combat_line(lowercase: &str) -> bool {
    !crate::stats::is_non_player_stat_line(lowercase)
        || lowercase
            .split_once(" to level of ")
            .is_some_and(|(amount, _)| amount.trim().parse::<f64>().is_ok())
}

fn summarize_chase_stats(
    lines: &[String],
    player_only: bool,
) -> (f64, f64, f64, f64, f64, f64, f64, f64, f64, f64) {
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
            if player_only && !player_combat_line(&l) {
                continue;
            }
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
            } else if l.contains("critical")
                && (l.contains("chance") || l.contains("bonus") || l.contains("multiplier"))
            {
                crit += v;
            } else if l.contains("to all resistances") {
                ele_res += v * 3.0;
                chaos_res += v;
            } else if l.contains("to all elemental resistances") {
                ele_res += v * 3.0;
            } else if l.contains("to fire and cold")
                || l.contains("to fire and lightning")
                || l.contains("to cold and lightning")
            {
                ele_res += v * 2.0;
            } else if l.contains("to fire and chaos")
                || l.contains("to cold and chaos")
                || l.contains("to lightning and chaos")
            {
                ele_res += v;
                chaos_res += v;
            } else if l.contains("to fire resistance")
                || l.contains("to cold resistance")
                || l.contains("to lightning resistance")
            {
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
    (
        skill_lvl, ms, spirit, rarity, speed, crit, chaos_res, ele_res, life, proj,
    )
}

fn chase_profile(lines: &[String]) -> HashMap<String, f64> {
    let mut profile = HashMap::new();
    for line in lines.iter().flat_map(|text| text.lines()) {
        let low = line.to_ascii_lowercase();
        if !player_combat_line(&low) {
            continue;
        }
        let Some(value) = crate::ml::first_number_pub(&low).filter(|v| *v > 0.0) else {
            continue;
        };
        let family = if let Some((_, skill)) = low.split_once("to level of ") {
            format!("skill:{skill}")
        } else if low.contains("increased attack speed") {
            "attack speed".into()
        } else if low.contains("increased cast speed") {
            "cast speed".into()
        } else if low.contains("critical")
            && (low.contains("chance") || low.contains("bonus") || low.contains("multiplier"))
        {
            let scope = if low.contains("attack") {
                "attack"
            } else if low.contains("spell") {
                "spell"
            } else {
                "global"
            };
            let stat = if low.contains("chance") {
                "chance"
            } else {
                "damage"
            };
            format!("{scope} crit {stat}")
        } else if low.contains("increased spell damage") {
            "spell damage".into()
        } else if low.contains("elemental damage with attacks") {
            "attack elemental damage".into()
        } else if low.contains("damage to attacks") && low.starts_with("adds ") {
            let Some(element) = ["physical", "fire", "cold", "lightning", "chaos"]
                .into_iter()
                .find(|element| low.contains(element))
            else {
                continue;
            };
            format!("attack {element} damage")
        } else {
            continue;
        };
        // A family is counted once even when it occurs in multiple affixes.
        profile
            .entry(family)
            .and_modify(|roll: &mut f64| *roll = roll.max(value))
            .or_insert(value);
    }
    profile
}

fn build_compatibility(
    item: &ParsedItem,
    market_lines: &[String],
    comparable_dps: bool,
) -> Option<(f64, &'static str)> {
    let class = item.item_class.to_ascii_lowercase();
    let eligible = item.rarity == Rarity::Rare
        && (item.is_weapon_class() || class.contains("ring") || class.contains("amulet"));
    if !eligible {
        return None;
    }
    let user_lines: Vec<_> = item
        .mods
        .iter()
        .filter(|m| !matches!(m.kind, ModKind::Rune | ModKind::Enchant))
        .map(|m| m.text.clone())
        .collect();
    let mut user = chase_profile(&user_lines);
    let mut market = chase_profile(market_lines);
    if comparable_dps {
        // Local attack speed is already included in the weapon DPS comparison.
        user.remove("attack speed");
        market.remove("attack speed");
    }
    if user.is_empty() {
        return None;
    }
    let archetype = detect_item_archetype(item);
    let (aligned, opposing) = market_lines
        .iter()
        .flat_map(|text| text.lines())
        .filter(|text| player_combat_line(&text.to_ascii_lowercase()))
        .filter_map(mod_offensive_side)
        .fold((0, 0), |(aligned, opposing), side| {
            if side == archetype {
                (aligned + 1, opposing)
            } else {
                (aligned, opposing + 1)
            }
        });
    let opposite = archetype != ItemArchetype::Generic && opposing > aligned;
    let distance = user
        .iter()
        .map(|(key, value)| {
            market.get(key).map_or(1.0, |other| {
                let relative = (other - value).abs() / value.max(*other);
                ((relative - 0.25) / 0.75).max(0.0)
            })
        })
        .sum::<f64>()
        / user.len() as f64;
    let missing_fit = 0.40 * distance;
    let extra_skill = market
        .keys()
        .any(|key| key.starts_with("skill:") && !user.contains_key(key));
    let extra_fit: f64 = if opposite || extra_skill { 0.25 } else { 0.0 };
    let penalty = missing_fit.max(extra_fit);
    Some((
        penalty,
        if opposite {
            "Different build"
        } else {
            "Different chase rolls"
        },
    ))
}

fn weapon_damage_mix(user: &ParsedItem, listing: &Listing) -> Option<(f64, &'static str)> {
    if user.rarity != Rarity::Rare || detect_item_archetype(user) != ItemArchetype::Attack {
        return None;
    }
    let weapon = user.weapon_props.as_ref()?;
    let user_dps = weapon.dps().filter(|dps| *dps >= 40.0)?;
    let market_dps = listing.item_summary.dps.filter(|dps| *dps >= 40.0)?;
    let market_pdps = listing
        .item_summary
        .pdps
        .or_else(|| (listing.item_summary.edps? >= market_dps * 0.98).then_some(0.0))?;
    let physical_share = (weapon.pdps().unwrap_or(0.0) / user_dps).clamp(0.0, 1.0);
    let market_physical_share = (market_pdps / market_dps).clamp(0.0, 1.0);
    let distance = (physical_share - market_physical_share).abs();
    Some((((distance - 0.20) * 0.45).max(0.0), "Different damage mix"))
}

/// Down-weights listings with materially different builds, chase affixes, or gear stats.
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

    let rare = user.rarity == Rarity::Rare;
    let (u_sk, u_ms, u_sp, u_iir, u_spd, u_cr, u_ch, u_el, u_li, u_pr) =
        summarize_chase_stats(&user_lines, rare);
    let (m_sk, m_ms, m_sp, m_iir, m_spd, m_cr, m_ch, m_el, m_li, m_pr) =
        summarize_chase_stats(&mkt_lines, rare);

    let mut penalty = 0.0_f64;
    let mut tags: Vec<String> = Vec::new();
    let is_boots = user.item_class.to_ascii_lowercase().contains("boot");
    let user_dps = user.weapon_props.as_ref().and_then(|weapon| weapon.dps());
    let comparable_dps = rare
        && detect_item_archetype(user) == ItemArchetype::Attack
        && user_dps.is_some_and(|dps| dps >= 40.0)
        && s.dps.is_some();
    let build = build_compatibility(user, &mkt_lines, comparable_dps);
    let build_fit = build
        .into_iter()
        .chain(weapon_damage_mix(user, listing))
        .max_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((distance, label)) = build_fit {
        if distance >= 0.05 {
            penalty += distance;
            tags.push(label.into());
        }
    }

    if build.is_none() && m_sk > u_sk + 0.5 {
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
    if build.is_none() && !comparable_dps && m_spd >= u_spd + 10.0 {
        penalty += 0.20;
        tags.push("+Speed".to_string());
    }
    if build.is_none() && m_cr >= u_cr + 15.0 {
        penalty += 0.18;
        tags.push("+Crit".to_string());
    }
    if m_ch >= u_ch + 20.0 {
        penalty += 0.15;
        tags.push(format!("+{}% Chaos", (m_ch - u_ch).round() as i32));
    }

    if let (Some(u_dps), Some(m_dps)) = (user_dps, s.dps) {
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
    let summary =
        (!tags.is_empty()).then(|| tags.into_iter().take(2).collect::<Vec<_>>().join(", "));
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

/// Checks whether a cached `Listing` satisfies a single UI `FilterRow` (including hybrid extras).
pub fn listing_matches_filter(listing: &Listing, row: &FilterRow) -> bool {
    if !row.enabled {
        return true;
    }
    let (min, max) = row.trade_bounds();
    let allows_presence = row.option.is_none();
    let primary_ok = listing_matches_stat(listing, &row.stat_id, min, max, allows_presence)
        || row
            .alt_ids
            .iter()
            .any(|aid| listing_matches_stat(listing, aid, min, max, allows_presence));
    if !primary_ok {
        return false;
    }
    row.extra_stats
        .iter()
        .all(|es| listing_matches_stat(listing, &es.stat_id, es.min, es.max, true))
}

fn listing_matches_stat(
    listing: &Listing,
    sid: &str,
    min: Option<f64>,
    max: Option<f64>,
    allows_presence: bool,
) -> bool {
    let val_opt: Option<f64> = if sid == "__spirit" {
        listing.item_summary.spirit.or_else(|| {
            listing
                .stat_values
                .iter()
                .find(|(k, _)| k == "__spirit")
                .map(|(_, v)| *v)
        })
    } else if let Some((_, v)) = listing.stat_values.iter().find(|(k, _)| k == sid) {
        Some(*v)
    } else {
        None
    };

    let exact_presence = || listing.stat_ids.iter().any(|id| id == sid);
    let val_opt = val_opt.or_else(|| {
        let suffix = sid.strip_prefix("explicit.")?;
        if !allows_presence || suffix.contains('|') || exact_presence() {
            return None;
        }

        // Wearable queries can represent these affixes by their explicit ID.
        // A single trusted roll can stand in for that ID when no exact stat exists.
        let mut values = listing.stat_values.iter().filter_map(|(id, value)| {
            let (category, id_suffix) = id.split_once('.')?;
            (id_suffix == suffix && matches!(category, "fractured" | "crafted" | "desecrated"))
                .then_some(*value)
        });
        let value = values.next()?;
        values.next().is_none().then_some(value)
    });
    let Some(val) = val_opt.filter(|v| v.is_finite()) else {
        return allows_presence && min.is_none() && max.is_none() && exact_presence();
    };
    if let Some(min_v) = min {
        if val + 1e-6 < min_v {
            return false;
        }
    }
    if let Some(max_v) = max {
        if val - 1e-6 > max_v {
            return false;
        }
    }
    true
}

/// Returns true if any filter enabled in `live` was disabled, given a lower `min`,
/// or given a higher/uncapped `max` in `current` (so the cached pool may omit valid matches).
pub fn filters_loosened_vs_live(live: &[FilterRow], current: &[FilterRow]) -> bool {
    for lf in live {
        if !lf.enabled {
            continue;
        }
        let Some(cf) = current.iter().find(|c| c.stat_id == lf.stat_id) else {
            return true;
        };
        if !cf.enabled {
            return true;
        }
        let (live_min, live_max) = lf.trade_bounds();
        let (current_min, current_max) = cf.trade_bounds();
        if let Some(lmin) = live_min {
            match current_min {
                Some(cmin) if cmin + 1e-6 < lmin => return true,
                None => return true,
                _ => {}
            }
        }
        if let Some(lmax) = live_max {
            match current_max {
                Some(cmax) if cmax - 1e-6 > lmax => return true,
                None => return true,
                _ => {}
            }
        }
    }
    false
}

fn should_apply_velocity(route: ItemRoute) -> bool {
    route != ItemRoute::WearableRare
}

fn low_confidence_floor_estimate(floor_ex: f64, note: String) -> PriceEstimate {
    PriceEstimate {
        quick_sell_ex: (floor_ex * 0.90).max(0.1),
        fair_low_ex: floor_ex * 0.85,
        list_price_ex: floor_ex,
        high_ex: floor_ex * 1.25,
        n_raw: 1,
        n_used: 1,
        confidence: Confidence::Low,
        confidence_pct: 30,
        stale_count: 0,
        notes: vec![note],
    }
}

fn filter_junk_currency_listings(listings: &[Listing]) -> (Vec<&Listing>, usize) {
    let real_cnt = listings
        .iter()
        .filter(|l| {
            !crate::trade::is_junk_currency(&l.currency)
                && l.adjusted_price_ex
                    .or(l.price_ex)
                    .is_some_and(|p| p.is_finite() && p > 0.0)
        })
        .count();
    if real_cnt < 3 {
        return (listings.iter().collect(), 0);
    }
    let mut kept = Vec::with_capacity(listings.len());
    let mut dropped = 0usize;
    for l in listings {
        let p = l.adjusted_price_ex.or(l.price_ex);
        let is_junk_low = crate::trade::is_junk_currency(&l.currency)
            && p.is_some_and(|v| v.is_finite() && v <= 2.5);
        if is_junk_low {
            dropped += 1;
        } else {
            kept.push(l);
        }
    }
    (kept, dropped)
}

/// Filters a fetched `Listing` pool locally by buyout flag and all enabled UI filters.
pub fn filter_listing_pool(
    pool: &[Listing],
    filters: &[FilterRow],
    instant_buyout_only: bool,
) -> Vec<Listing> {
    pool.iter()
        .filter(|l| !instant_buyout_only || l.buyout_kind == BuyoutKind::InstantBuyout)
        .filter(|l| filters.iter().all(|f| listing_matches_filter(l, f)))
        .cloned()
        .collect()
}
