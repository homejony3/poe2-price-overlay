use crate::estimate::{weighted_quantile, Confidence, PriceEstimate};
use crate::item::{ParsedItem, Rarity};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

const RETENTION_DAYS: i64 = 14;
const UNIQUE_MAX_AGE_DAYS: i64 = 7;
const MAX_OBSERVATIONS: usize = 4_000;
const COMPACT_THRESHOLD: usize = 4_500;
const MAX_RIDGE_FEATURES: usize = 40;
const RIDGE_LAMBDA: f64 = 4.0;
const RIDGE_ITERS: usize = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    #[serde(default)]
    pub listing_key: Option<u64>,
    #[serde(default)]
    pub seller_key: Option<u64>,
    pub league: String,
    pub item_class: String,
    pub base_type: String,
    pub rarity: Rarity,
    pub ilvl: Option<u32>,
    pub stats: Vec<(String, f64)>,
    pub price_ex: f64,
    pub indexed: Option<DateTime<Utc>>,
    pub fetched_at: DateTime<Utc>,
    #[serde(default)]
    pub corrupted: bool,
    #[serde(default)]
    pub name: Option<String>,
}

pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |digest, byte| {
        (digest ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}

fn legacy_key(obs: &Observation) -> u64 {
    let mut stats = obs.stats.clone();
    stats.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let key = serde_json::to_vec(&(
        obs.league.to_ascii_lowercase(),
        obs.item_class.to_ascii_lowercase(),
        obs.base_type.to_ascii_lowercase(),
        obs.rarity,
        obs.ilvl,
        obs.corrupted,
        obs.indexed,
        stats,
    ))
    .unwrap_or_default();
    fingerprint(&key)
}

fn independent_observations(
    existing: &[Observation],
    mut candidates: Vec<Observation>,
) -> Vec<Observation> {
    let now = Utc::now();
    let cutoff = now - Duration::days(RETENTION_DAYS);
    // Keep the first evidence of a listing. Cache hits or replayed rows must
    // never renew its age.
    candidates.sort_by_key(|obs| obs.fetched_at);
    let mut listing_keys = HashSet::new();
    let mut legacy_keys = HashSet::new();
    let mut unkeyed = HashSet::new();
    for obs in existing {
        if let Some(key) = obs.listing_key {
            listing_keys.insert(key);
        } else {
            unkeyed.insert(legacy_key(obs));
        }
        legacy_keys.insert(legacy_key(obs));
    }
    candidates.retain(|obs| {
        let legacy = legacy_key(obs);
        let distinct = match obs.listing_key {
            Some(key) => listing_keys.insert(key) && !unkeyed.contains(&legacy),
            None => !legacy_keys.contains(&legacy) && unkeyed.insert(legacy),
        };
        legacy_keys.insert(legacy);
        distinct
            && obs.fetched_at >= cutoff
            && obs.fetched_at <= now
            && obs.price_ex.is_finite()
            && obs.price_ex > 0.0
    });
    candidates
}

#[cfg(test)]
mod quality_tests {
    use super::*;

    fn ask(now: DateTime<Utc>, key: Option<u64>) -> Observation {
        Observation {
            listing_key: key,
            seller_key: key,
            league: "Current".into(),
            item_class: "Rings".into(),
            base_type: "Ruby Ring".into(),
            rarity: Rarity::Rare,
            ilvl: Some(80),
            stats: vec![("explicit.life".into(), 110.0)],
            price_ex: 10.0,
            indexed: Some(now - Duration::hours(3)),
            fetched_at: now - Duration::hours(2),
            corrupted: false,
            name: None,
        }
    }

    #[test]
    fn legacy_replays_and_known_ids_keep_earliest_observation() {
        let now = Utc::now();
        for id in [None, Some(99)] {
            let first = ask(now, id);
            let mut replay = first.clone();
            replay.fetched_at = now - Duration::minutes(1);
            replay.price_ex = 12.0;
            let rows = independent_observations(&[], vec![replay.clone(), first.clone()]);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].fetched_at, first.fetched_at);
            assert!(independent_observations(&rows, vec![replay]).is_empty());
        }
    }

    #[test]
    fn market_premium_requires_same_base_same_league_and_independent_sellers() {
        let now = Utc::now();
        let item = crate::parse_item_text(
            "Item Class: Rings\nRarity: Rare\nSample\nRuby Ring\n--------\nItem Level: 80\n--------\n+110 to maximum Life"
        ).unwrap();
        let ids = HashSet::from(["explicit.life".into(), "explicit.mana".into()]);
        let mut rows = Vec::new();
        for i in 0..10 {
            let mut row = ask(now, Some(i));
            if i >= 5 {
                row.stats.push(("explicit.mana".into(), 110.0));
                row.price_ex = 30.0;
            }
            rows.push(row);
        }
        let mut predictor = KnnPredictor {
            path: PathBuf::new(),
            model_path: PathBuf::new(),
            observations: rows,
            model: MarketModel::default(),
        };
        let positive = predictor.comparable_premiums("Current", &item, &ids, now);
        assert!((0.0..=8.0).contains(&positive["explicit.mana"]));
        assert!(positive["explicit.mana"] > 0.0);
        assert!(predictor
            .comparable_premiums("Other", &item, &ids, now)
            .is_empty());
        predictor.observations[5].base_type = "Breach Ring".into();
        assert!(predictor
            .comparable_premiums("Current", &item, &ids, now)
            .is_empty());
        predictor.observations[5].base_type = "Ruby Ring".into();
        predictor.observations[5].seller_key = predictor.observations[6].seller_key;
        assert!(predictor
            .comparable_premiums("Current", &item, &ids, now)
            .is_empty());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UniquePriceEntry {
    pub quick_ex: f64,
    pub list_ex: f64,
    pub high_ex: f64,
    pub n_samples: usize,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatTrend {
    pub premium_per_unit_ex: f64,
    pub median_val: f64,
    pub count: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClassTrend {
    pub sample_count: usize,
    pub median_ex: f64,
    #[serde(default)]
    pub min_ex: f64,
    #[serde(default)]
    pub max_ex: f64,
    pub base_medians: HashMap<String, f64>,
    pub stat_premiums: HashMap<String, StatTrend>,
    #[serde(default)]
    pub log_intercept: f64,
    #[serde(default)]
    pub feature_scales: HashMap<String, f64>,
    #[serde(default)]
    pub feature_weights: HashMap<String, f64>,
    #[serde(default)]
    pub base_log_offsets: HashMap<String, f64>,
}

impl ClassTrend {
    /// Evaluates the learned log-price Ridge regression model on an item.
    pub fn predict_ridge_ex(&self, base_type: &str, item_stats: &[(String, f64)]) -> Option<f64> {
        if self.sample_count < 12 || self.feature_scales.is_empty() {
            return None;
        }
        let mut pred_log = self.log_intercept;
        let base_low = base_type.trim().to_ascii_lowercase();
        if let Some(&off) = self.base_log_offsets.get(&base_low) {
            pred_log += off;
        }
        for (id, val) in item_stats {
            if !val.is_finite() || *val <= 0.0 {
                continue;
            }
            if let (Some(&scale), Some(&w)) =
                (self.feature_scales.get(id), self.feature_weights.get(id))
            {
                let z = (*val / scale.max(1e-3)).clamp(0.0, 4.0);
                pred_log += w * z;
            }
        }
        let raw = pred_log.exp();
        if !raw.is_finite() {
            return None;
        }
        let lo = (self.min_ex * 0.5).max(0.3);
        let hi = (self.max_ex * 2.0).max(50.0);
        Some(raw.clamp(lo, hi))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MarketModel {
    pub uniques: HashMap<String, UniquePriceEntry>,
    pub class_baselines: HashMap<String, ClassTrend>,
}

impl MarketModel {
    pub fn build(observations: &[Observation]) -> Self {
        let now = Utc::now();
        let cutoff = now - Duration::days(RETENTION_DAYS);
        let unique_cutoff = now - Duration::days(UNIQUE_MAX_AGE_DAYS);

        let mut unique_groups: HashMap<String, Vec<(f64, DateTime<Utc>)>> = HashMap::new();
        let mut class_groups: HashMap<String, Vec<&Observation>> = HashMap::new();

        for obs in observations {
            if obs.fetched_at < cutoff || !obs.price_ex.is_finite() || obs.price_ex <= 0.0 {
                continue;
            }
            if obs.rarity == Rarity::Unique && obs.fetched_at >= unique_cutoff {
                let u_name = obs
                    .name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or(&obs.base_type)
                    .trim()
                    .to_ascii_lowercase();
                if !u_name.is_empty() {
                    let key = format!(
                        "{}::{}::{}",
                        obs.league.trim().to_ascii_lowercase(),
                        u_name,
                        obs.corrupted
                    );
                    unique_groups
                        .entry(key)
                        .or_default()
                        .push((obs.price_ex, obs.fetched_at));
                }
            } else if obs.rarity.is_gear() {
                let key = format!(
                    "{}::{}",
                    obs.league.trim().to_ascii_lowercase(),
                    obs.item_class.trim().to_ascii_lowercase()
                );
                class_groups.entry(key).or_default().push(obs);
            }
        }

        let mut uniques = HashMap::new();
        for (key, entries) in unique_groups {
            let mut pairs: Vec<(f64, f64)> = entries
                .iter()
                .map(|(p, ts)| {
                    let age = now.signed_duration_since(*ts);
                    let w = if age < Duration::hours(24) { 1.0 } else { 0.6 };
                    (*p, w)
                })
                .collect();
            pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let updated_at = entries.iter().map(|(_, ts)| *ts).max().unwrap_or(now);
            uniques.insert(
                key,
                UniquePriceEntry {
                    quick_ex: weighted_quantile(&pairs, 0.15),
                    list_ex: weighted_quantile(&pairs, 0.30),
                    high_ex: weighted_quantile(&pairs, 0.75),
                    n_samples: pairs.len(),
                    updated_at,
                },
            );
        }

        let mut class_baselines = HashMap::new();
        for (key, list) in class_groups {
            let sample_count = list.len();
            if sample_count == 0 {
                continue;
            }
            let mut prices: Vec<f64> = list.iter().map(|o| o.price_ex).collect();
            prices.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median_ex = simple_median(&prices);
            let min_ex = *prices.first().unwrap_or(&0.5);
            let max_ex = *prices.last().unwrap_or(&50.0);

            let mut by_base: HashMap<String, Vec<f64>> = HashMap::new();
            let mut by_stat: HashMap<String, Vec<(f64, f64)>> = HashMap::new();
            let mut feat_vals: HashMap<String, Vec<f64>> = HashMap::new();

            for obs in &list {
                let b = obs.base_type.trim().to_ascii_lowercase();
                if !b.is_empty() {
                    by_base.entry(b).or_default().push(obs.price_ex);
                }
                for (id, val) in &obs.stats {
                    if val.is_finite() && *val > 0.0 {
                        feat_vals.entry(id.clone()).or_default().push(*val);
                        if !id.starts_with("__") {
                            by_stat
                                .entry(id.clone())
                                .or_default()
                                .push((*val, obs.price_ex));
                        }
                    }
                }
            }

            let mut base_medians = HashMap::new();
            for (b, mut bp) in by_base {
                if bp.len() >= 3 {
                    bp.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    base_medians.insert(b, simple_median(&bp));
                }
            }

            let mut stat_premiums = HashMap::new();
            for (id, vp) in by_stat {
                if vp.len() < 3 {
                    continue;
                }
                let mut vals: Vec<f64> = vp.iter().map(|(v, _)| *v).collect();
                let mut s_prices: Vec<f64> = vp.iter().map(|(_, p)| *p).collect();
                vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                s_prices.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let med_val = simple_median(&vals);
                let med_price = simple_median(&s_prices);
                let premium = ((med_price - median_ex) / med_val.max(1.0)).max(0.0);
                stat_premiums.insert(
                    id,
                    StatTrend {
                        premium_per_unit_ex: premium,
                        median_val: med_val,
                        count: vp.len(),
                    },
                );
            }

            // Fast log-price Ridge regression via coordinate descent (6 iterations).
            let (log_intercept, feature_scales, feature_weights, base_log_offsets) =
                if sample_count >= 12 {
                    fit_log_ridge(&list, &feat_vals, &base_medians)
                } else {
                    (
                        median_ex.max(0.1).ln(),
                        HashMap::new(),
                        HashMap::new(),
                        HashMap::new(),
                    )
                };

            class_baselines.insert(
                key,
                ClassTrend {
                    sample_count,
                    median_ex,
                    min_ex,
                    max_ex,
                    base_medians,
                    stat_premiums,
                    log_intercept,
                    feature_scales,
                    feature_weights,
                    base_log_offsets,
                },
            );
        }

        Self {
            uniques,
            class_baselines,
        }
    }
}

type StatCoefficients = HashMap<String, f64>;

fn fit_log_ridge(
    list: &[&Observation],
    feat_vals: &HashMap<String, Vec<f64>>,
    base_medians: &HashMap<String, f64>,
) -> (f64, StatCoefficients, StatCoefficients, StatCoefficients) {
    // Select synthetic equipment features + top frequent stat IDs (up to MAX_RIDGE_FEATURES).
    let mut feat_counts: Vec<(&String, usize, bool)> = feat_vals
        .iter()
        .filter(|(_, vs)| vs.len() >= 2)
        .map(|(k, vs)| (k, vs.len(), k.starts_with("__")))
        .collect();
    feat_counts.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));
    feat_counts.truncate(MAX_RIDGE_FEATURES);

    let mut feature_scales = HashMap::with_capacity(feat_counts.len());
    let mut feature_idx = HashMap::with_capacity(feat_counts.len());
    let mut feat_names = Vec::with_capacity(feat_counts.len());
    for (idx, (id, _, _)) in feat_counts.into_iter().enumerate() {
        let mut vs = feat_vals[id].clone();
        vs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let scale = simple_median(&vs).max(1.0);
        feature_scales.insert(id.clone(), scale);
        feature_idx.insert(id.as_str(), idx);
        feat_names.push(id.clone());
    }

    let n = list.len();
    let f = feat_names.len();
    let ys: Vec<f64> = list.iter().map(|o| o.price_ex.max(0.05).ln()).collect();
    let bases: Vec<String> = list
        .iter()
        .map(|o| o.base_type.trim().to_ascii_lowercase())
        .collect();

    // Sparse standardized feature rows: Vec<(feat_idx, z_val)>.
    let rows: Vec<Vec<(usize, f64)>> = list
        .iter()
        .map(|obs| {
            let mut r = Vec::new();
            for (id, val) in &obs.stats {
                if !val.is_finite() || *val <= 0.0 {
                    continue;
                }
                if let Some(&idx) = feature_idx.get(id.as_str()) {
                    let scale = feature_scales[&feat_names[idx]];
                    let z = (*val / scale).clamp(0.0, 4.0);
                    r.push((idx, z));
                }
            }
            r
        })
        .collect();

    // Precompute column postings for O(nnz) coordinate descent.
    let mut col_entries: Vec<Vec<(usize, f64)>> = vec![Vec::new(); f];
    let mut col_sq: Vec<f64> = vec![0.0; f];
    for (row_i, row) in rows.iter().enumerate() {
        for &(col_j, z) in row {
            col_entries[col_j].push((row_i, z));
            col_sq[col_j] += z * z;
        }
    }

    let mut intercept = ys.iter().sum::<f64>() / n as f64;
    let mut weights = vec![0.0_f64; f];
    let mut base_offsets: HashMap<String, f64> =
        base_medians.keys().map(|b| (b.clone(), 0.0)).collect();

    // Maintain residuals r_i = y_i - y_hat_i.
    let mut resid: Vec<f64> = ys.iter().map(|&y| y - intercept).collect();

    for _ in 0..RIDGE_ITERS {
        // Intercept update.
        let mean_r = resid.iter().sum::<f64>() / n as f64;
        intercept += mean_r;
        for r in &mut resid {
            *r -= mean_r;
        }

        // Feature weight updates.
        for j in 0..f {
            let denom = col_sq[j] + RIDGE_LAMBDA;
            if denom <= 1e-9 || col_entries[j].is_empty() {
                continue;
            }
            let old_w = weights[j];
            let mut dot = 0.0;
            for &(row_i, z) in &col_entries[j] {
                dot += z * (resid[row_i] + old_w * z);
            }
            let new_w = (dot / denom).clamp(-1.5, 2.5);
            let delta = new_w - old_w;
            if delta.abs() > 1e-6 {
                weights[j] = new_w;
                for &(row_i, z) in &col_entries[j] {
                    resid[row_i] -= delta * z;
                }
            }
        }

        // Base-type residual offsets.
        let mut base_sum: HashMap<&str, (f64, usize)> = HashMap::new();
        for (i, b) in bases.iter().enumerate() {
            if let Some(&old_off) = base_offsets.get(b) {
                let entry = base_sum.entry(b.as_str()).or_insert((0.0, 0));
                entry.0 += resid[i] + old_off;
                entry.1 += 1;
            }
        }
        let mut deltas: HashMap<String, f64> = HashMap::new();
        for (b, (s, c)) in base_sum {
            let old_off = base_offsets.get(b).copied().unwrap_or(0.0);
            let new_off = (s / (c as f64 + RIDGE_LAMBDA)).clamp(-1.5, 1.5);
            let d = new_off - old_off;
            if d.abs() > 1e-6 {
                base_offsets.insert(b.to_string(), new_off);
                deltas.insert(b.to_string(), d);
            }
        }
        if !deltas.is_empty() {
            for (i, b) in bases.iter().enumerate() {
                if let Some(&d) = deltas.get(b) {
                    resid[i] -= d;
                }
            }
        }
    }

    let mut feature_weights = HashMap::with_capacity(f);
    for (j, name) in feat_names.into_iter().enumerate() {
        if weights[j].abs() > 1e-4 {
            feature_weights.insert(name, weights[j]);
        }
    }

    (intercept, feature_scales, feature_weights, base_offsets)
}

/// Append fetched listings to `observations.jsonl`.
pub fn append_observations(path: &Path, observations: &[Observation]) -> std::io::Result<()> {
    if observations.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    for obs in observations {
        if let Ok(line) = serde_json::to_string(obs) {
            let _ = writeln!(file, "{}", line);
        }
    }
    Ok(())
}

fn rewrite_observations(path: &Path, observations: &[Observation]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::File::create(path)?;
    for obs in observations {
        if let Ok(line) = serde_json::to_string(obs) {
            let _ = writeln!(file, "{}", line);
        }
    }
    Ok(())
}

/// Local market-trend + log-price Ridge + k-NN predictor backed by `observations.jsonl` and `market_model.json`.
#[derive(Debug, Clone)]
pub struct KnnPredictor {
    path: PathBuf,
    model_path: PathBuf,
    observations: Vec<Observation>,
    pub model: MarketModel,
}

impl KnnPredictor {
    pub fn load(path: PathBuf) -> Self {
        let model_path = path
            .parent()
            .map(|p| p.join("market_model.json"))
            .unwrap_or_else(|| PathBuf::from("market_model.json"));
        let mut observations = Vec::new();
        let mut raw_lines = 0usize;
        if let Ok(file) = fs::File::open(&path) {
            let reader = BufReader::new(file);
            for line in reader.lines().map_while(Result::ok) {
                raw_lines += 1;
                if let Ok(obs) = serde_json::from_str::<Observation>(&line) {
                    observations.push(obs);
                }
            }
        }
        observations = independent_observations(&[], observations);
        if observations.len() > MAX_OBSERVATIONS {
            let drop_n = observations.len() - MAX_OBSERVATIONS;
            observations.drain(0..drop_n);
        }
        if raw_lines > COMPACT_THRESHOLD {
            let _ = rewrite_observations(&path, &observations);
        }

        let model = MarketModel::build(&observations);
        let pred = Self {
            path,
            model_path,
            observations,
            model,
        };
        if !pred.observations.is_empty() {
            pred.save_model();
        }
        pred
    }

    pub fn observation_count(&self) -> usize {
        self.observations.len()
    }

    pub fn observations(&self) -> &[Observation] {
        &self.observations
    }

    pub fn fresh_observation_count(&self, hours: i64) -> usize {
        let cutoff = Utc::now() - Duration::hours(hours);
        self.observations
            .iter()
            .filter(|o| o.fetched_at >= cutoff)
            .count()
    }

    pub fn record(&mut self, obs: Vec<Observation>) -> usize {
        let obs = independent_observations(&self.observations, obs);
        if obs.is_empty() {
            return 0;
        }
        let accepted = obs.len();
        let _ = append_observations(&self.path, &obs);
        self.observations.extend(obs);
        if self.observations.len() > MAX_OBSERVATIONS {
            let drop_n = self.observations.len() - MAX_OBSERVATIONS;
            self.observations.drain(0..drop_n);
        }
        self.model = MarketModel::build(&self.observations);
        self.save_model();
        accepted
    }

    fn save_model(&self) {
        if let Some(parent) = self.model_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(&self.model) {
            let _ = fs::write(&self.model_path, json);
        }
    }

    pub fn class_trend(&self, league: &str, item_class: &str) -> Option<&ClassTrend> {
        let key = format!(
            "{}::{}",
            league.trim().to_ascii_lowercase(),
            item_class.trim().to_ascii_lowercase()
        );
        self.model.class_baselines.get(&key)
    }

    /// Small directional boosts from seller-independent asking prices on the
    /// same base, league and item condition. These are associations, not appraisals.
    pub(crate) fn comparable_premiums(
        &self,
        league: &str,
        item: &ParsedItem,
        stat_ids: &HashSet<String>,
        now: DateTime<Utc>,
    ) -> HashMap<String, f64> {
        let cutoff = now - Duration::days(7);
        let mut sellers = HashSet::new();
        let mut rows: Vec<_> = self
            .observations
            .iter()
            .filter(|obs| {
                obs.listing_key.is_some()
                    && obs.seller_key.is_some()
                    && obs.fetched_at >= cutoff
                    && obs.fetched_at <= now
                    && obs.indexed.is_some_and(|at| at >= cutoff && at <= now)
                    && obs.league.eq_ignore_ascii_case(league)
                    && obs.item_class.eq_ignore_ascii_case(&item.item_class)
                    && obs.base_type.eq_ignore_ascii_case(&item.base_type)
                    && obs.rarity == item.rarity
                    && obs.corrupted == item.corrupted
                    && obs
                        .ilvl
                        .zip(item.ilvl)
                        .is_some_and(|(a, b)| a.abs_diff(b) <= 5)
            })
            .collect();
        rows.sort_unstable_by_key(|obs| std::cmp::Reverse(obs.fetched_at));
        rows.retain(|obs| sellers.insert(obs.seller_key));
        rows.truncate(128);
        let mut premiums = HashMap::new();
        for id in stat_ids {
            let mut matched = Vec::new();
            let mut unmatched = Vec::new();
            for obs in &rows {
                let comparable = obs.stats.iter().any(|(key, value)| {
                    key != id && stat_ids.contains(key) && value.is_finite() && *value > 0.0
                });
                if !comparable || !obs.price_ex.is_finite() || obs.price_ex <= 0.0 {
                    continue;
                }
                let has_stat = obs
                    .stats
                    .iter()
                    .any(|(key, val)| key == id && val.is_finite() && *val > 0.0);
                let group = if has_stat {
                    &mut matched
                } else {
                    &mut unmatched
                };
                group.push(obs.price_ex);
            }
            let smaller = matched.len().min(unmatched.len());
            if smaller < 5 {
                continue;
            }
            matched.sort_unstable_by(f64::total_cmp);
            unmatched.sort_unstable_by(f64::total_cmp);
            let difference = (matched[matched.len() / 2] / unmatched[unmatched.len() / 2]).ln();
            let weight = smaller as f64 / (smaller as f64 + 12.0);
            premiums.insert(id.clone(), (difference * 10.0 * weight).clamp(-5.0, 8.0));
        }
        premiums
    }

    /// Secondary k-NN estimate shown alongside live Trade results (>= 8 neighbors, sim >= 0.6).
    pub fn predict(
        &self,
        item_stats: &[(String, f64)],
        item_class: &str,
        league: &str,
    ) -> Option<(f64, usize)> {
        let res = self.knn_stats(item_stats, item_class, league, 0.6, 8)?;
        Some((res.list_ex, res.count))
    }

    fn knn_stats(
        &self,
        item_stats: &[(String, f64)],
        item_class: &str,
        league: &str,
        min_sim: f64,
        min_neighbors: usize,
    ) -> Option<KnnResult> {
        if item_stats.is_empty() {
            return None;
        }
        let cutoff = Utc::now() - Duration::days(RETENTION_DAYS);
        let item_map: HashMap<&str, f64> = item_stats
            .iter()
            .filter(|(_, v)| v.is_finite() && *v != 0.0)
            .map(|(k, v)| (k.as_str(), *v))
            .collect();
        if item_map.is_empty() {
            return None;
        }

        let mut neighbors: Vec<(f64, f64)> = Vec::new();
        for obs in &self.observations {
            if obs.fetched_at < cutoff {
                continue;
            }
            if !obs.league.eq_ignore_ascii_case(league)
                || !obs.item_class.eq_ignore_ascii_case(item_class)
            {
                continue;
            }
            let sim = stat_similarity(&item_map, &obs.stats);
            if sim >= min_sim {
                neighbors.push((sim, obs.price_ex));
            }
        }

        if neighbors.len() < min_neighbors {
            return None;
        }

        neighbors.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        neighbors.truncate(15);
        let count = neighbors.len();
        let mean_sim = neighbors.iter().map(|(s, _)| *s).sum::<f64>() / count as f64;

        let mut pw: Vec<(f64, f64)> = neighbors.into_iter().map(|(s, p)| (p, s)).collect();
        pw.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let quick_ex = weighted_quantile(&pw, 0.15);
        let list_ex = weighted_quantile(&pw, 0.30);
        let high_ex = weighted_quantile(&pw, 0.75);
        if list_ex.is_finite() && list_ex > 0.0 {
            Some(KnnResult {
                quick_ex,
                list_ex,
                high_ex,
                count,
                mean_sim,
            })
        } else {
            None
        }
    }

    /// Instant (< 5 ms) local price estimate combining:
    /// - Unique index (for Uniques)
    /// - Layer A: Local k-NN over similar cached listings
    /// - Layer B: Log-price Ridge regression model
    /// - Layer C: Cold-start PoE2 market priors
    pub fn predict_instant_gear(
        &self,
        item: &ParsedItem,
        item_stats: &[(String, f64)],
        pseudos: &HashMap<String, f64>,
        league: &str,
        divine_in_ex: Option<f64>,
    ) -> (PriceEstimate, String) {
        let league_low = league.trim().to_ascii_lowercase();

        if item.rarity == Rarity::Unique {
            let u_name = item
                .name
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(&item.base_type)
                .trim()
                .to_ascii_lowercase();
            let key = format!("{}::{}::{}", league_low, u_name, item.corrupted);
            if let Some(entry) = self.model.uniques.get(&key) {
                let conf = if entry.n_samples >= 5 {
                    Confidence::Medium
                } else {
                    Confidence::Low
                };
                return (
                    PriceEstimate {
                        quick_sell_ex: entry.quick_ex,
                        fair_low_ex: entry.quick_ex,
                        list_price_ex: entry.list_ex,
                        high_ex: entry.high_ex,
                        n_raw: entry.n_samples,
                        n_used: entry.n_samples,
                        confidence: conf,
                        confidence_pct: match conf {
                            Confidence::High => 80,
                            Confidence::Medium => 55,
                            Confidence::Low => 30,
                            Confidence::None => 0,
                        },
                        stale_count: 0,
                        notes: vec![format!(
                            "Instant local unique trend ({} listings)",
                            entry.n_samples
                        )],
                    },
                    "Local unique trend".to_string(),
                );
            }
            return (
                PriceEstimate::empty(0, "Unseen unique — checking live trade..."),
                "Unseen unique".to_string(),
            );
        }

        // Layer A: k-NN.
        let layer_a = self.knn_stats(item_stats, &item.item_class, league, 0.45, 3);

        // Layer B: Log-price Ridge regression (falls back to base median + stat premiums).
        let class_key = format!(
            "{}::{}",
            league_low,
            item.item_class.trim().to_ascii_lowercase()
        );
        let layer_b = self
            .model
            .class_baselines
            .get(&class_key)
            .filter(|ct| ct.sample_count >= 10)
            .and_then(|ct| {
                let est = ct
                    .predict_ridge_ex(&item.base_type, item_stats)
                    .unwrap_or_else(|| {
                        let base_low = item.base_type.trim().to_ascii_lowercase();
                        let mut e = ct
                            .base_medians
                            .get(&base_low)
                            .copied()
                            .unwrap_or(ct.median_ex);
                        let mut contribs: Vec<f64> = item_stats
                            .iter()
                            .filter(|(id, v)| !id.starts_with("__") && *v > 0.0)
                            .filter_map(|(id, v)| {
                                let st = ct.stat_premiums.get(id)?;
                                let c = *v * st.premium_per_unit_ex;
                                (c.is_finite() && c > 0.0).then_some(c)
                            })
                            .collect();
                        contribs
                            .sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
                        e += contribs.into_iter().take(4).sum::<f64>();
                        e.clamp(0.5, (ct.median_ex * 50.0).max(50.0))
                    });
                est.is_finite().then_some((est, ct.sample_count))
            });

        match (layer_a, layer_b) {
            (Some(a), Some((b_ex, _b_n))) => {
                let spread = (a.high_ex - a.quick_ex) / a.list_ex.max(0.1);
                let (w_a, w_b, conf) = if a.count >= 8 && a.mean_sim >= 0.58 && spread < 0.7 {
                    (0.65, 0.35, Confidence::High)
                } else if a.count >= 5 && a.mean_sim >= 0.52 {
                    (0.65, 0.35, Confidence::Medium)
                } else {
                    (0.5, 0.5, Confidence::Low)
                };
                let quick = w_a * a.quick_ex + w_b * (0.75 * b_ex);
                let list = w_a * a.list_ex + w_b * b_ex;
                let high = w_a * a.high_ex + w_b * (1.35 * b_ex);
                (
                    PriceEstimate {
                        quick_sell_ex: quick,
                        fair_low_ex: quick,
                        list_price_ex: list,
                        high_ex: high,
                        n_raw: a.count,
                        n_used: a.count,
                        confidence: conf,
                        confidence_pct: match conf {
                            Confidence::High => 78,
                            Confidence::Medium => 55,
                            Confidence::Low => 35,
                            Confidence::None => 0,
                        },
                        stale_count: 0,
                        notes: vec![format!(
                            "Instant local model ({} similar listings)",
                            a.count
                        )],
                    },
                    "Local Trend (k-NN + Ridge)".to_string(),
                )
            }
            (None, Some((b_ex, b_n))) => {
                let conf = if b_n >= 40 {
                    Confidence::Medium
                } else {
                    Confidence::Low
                };
                (
                    PriceEstimate {
                        quick_sell_ex: b_ex * 0.75,
                        fair_low_ex: b_ex * 0.85,
                        list_price_ex: b_ex,
                        high_ex: b_ex * 1.35,
                        n_raw: b_n,
                        n_used: b_n,
                        confidence: conf,
                        confidence_pct: if conf == Confidence::Medium { 50 } else { 30 },
                        stale_count: 0,
                        notes: vec![format!("Instant log-price model ({} class listings)", b_n)],
                    },
                    "Local Trend (Ridge model)".to_string(),
                )
            }
            (Some(a), None) => (
                PriceEstimate {
                    quick_sell_ex: a.quick_ex,
                    fair_low_ex: a.quick_ex,
                    list_price_ex: a.list_ex,
                    high_ex: a.high_ex,
                    n_raw: a.count,
                    n_used: a.count,
                    confidence: if a.count >= 5 {
                        Confidence::Medium
                    } else {
                        Confidence::Low
                    },
                    confidence_pct: if a.count >= 5 { 52 } else { 32 },
                    stale_count: 0,
                    notes: vec![format!(
                        "Instant local trend ({} similar listings)",
                        a.count
                    )],
                },
                "Local Trend (k-NN)".to_string(),
            ),
            (None, None) => {
                let score = cold_start_prior_ex(item, pseudos, divine_in_ex);
                (
                    PriceEstimate {
                        quick_sell_ex: (score * 0.7).max(0.3),
                        fair_low_ex: (score * 0.75).max(0.3),
                        list_price_ex: score,
                        high_ex: score * 1.5,
                        n_raw: 0,
                        n_used: 0,
                        confidence: Confidence::Low,
                        confidence_pct: 20,
                        stale_count: 0,
                        notes: vec![
                            "Instant estimate (PoE2 priors — building local DB)".to_string()
                        ],
                    },
                    "PoE2 market priors".to_string(),
                )
            }
        }
    }
}

struct KnnResult {
    quick_ex: f64,
    list_ex: f64,
    high_ex: f64,
    count: usize,
    mean_sim: f64,
}

fn cold_start_prior_ex(
    item: &ParsedItem,
    pseudos: &HashMap<String, f64>,
    divine_in_ex: Option<f64>,
) -> f64 {
    let mut score = 0.0;
    let mut strong_hits = 0usize;

    for (id, &val) in pseudos {
        let low = id.to_ascii_lowercase();
        if low.contains("total_elemental_resistance") {
            if val >= 120.0 {
                score += 15.0;
                strong_hits += 1;
            } else if val >= 90.0 {
                score += 5.0;
                strong_hits += 1;
            } else if val >= 60.0 {
                score += 1.5;
            }
        } else if low.contains("chaos_resistance") {
            if val >= 30.0 {
                score += 10.0;
                strong_hits += 1;
            } else if val >= 20.0 {
                score += 3.0;
                strong_hits += 1;
            }
        } else if low.contains("total_life") || low.ends_with("maximum_life") {
            if val >= 140.0 {
                score += 15.0;
                strong_hits += 1;
            } else if val >= 100.0 {
                score += 5.0;
                strong_hits += 1;
            } else if val >= 60.0 {
                score += 1.0;
            }
        }
    }

    let cls = item.item_class.to_ascii_lowercase();
    for m in &item.mods {
        let low = m.text.to_ascii_lowercase();
        let v = m.values.first().copied().unwrap_or(0.0);
        if cls.contains("boots") && low.contains("movement speed") {
            if v >= 35.0 {
                score += 25.0;
                strong_hits += 1;
            } else if v >= 30.0 {
                score += 8.0;
                strong_hits += 1;
            } else if v >= 25.0 {
                score += 2.0;
            }
        } else if low.contains("to level of all") {
            if v >= 4.0 {
                score += 60.0;
                strong_hits += 1;
            } else if v >= 3.0 {
                score += 25.0;
                strong_hits += 1;
            } else if v >= 2.0 {
                score += 8.0;
                strong_hits += 1;
            } else if v >= 1.0 {
                score += 2.0;
            }
        } else if low.contains("to spirit") {
            if v >= 50.0 {
                score += 12.0;
                strong_hits += 1;
            } else if v >= 30.0 {
                score += 3.0;
                strong_hits += 1;
            }
        } else if ((low.contains("critical hit chance") || low.contains("critical damage bonus"))
            && v >= 20.0)
            || ((low.contains("attack speed") || low.contains("cast speed")) && v >= 12.0)
        {
            score += 2.0;
        }
    }

    if let Some(wp) = &item.weapon_props {
        if let Some(dps) = wp.dps() {
            if dps >= 600.0 {
                score += 40.0;
                strong_hits += 1;
            } else if dps >= 400.0 {
                score += 10.0;
                strong_hits += 1;
            } else if dps >= 250.0 {
                score += 2.0;
            }
        }
    }

    if let Some(ap) = &item.armour_props {
        if let Some(es) = ap.energy_shield {
            if es >= 500.0 {
                score += 20.0;
                strong_hits += 1;
            } else if es >= 300.0 {
                score += 4.0;
                strong_hits += 1;
            }
        }
    }

    if item.ilvl.unwrap_or(0) >= 80 {
        score += 1.0;
    }

    if strong_hits >= 4 {
        score *= 2.5;
    } else if strong_hits >= 3 {
        score *= 1.5;
    }

    let scale = (divine_in_ex.unwrap_or(200.0) / 200.0).clamp(0.5, 3.0);
    let scaled = score * scale;
    if scaled < 0.8 {
        0.5
    } else {
        scaled
    }
}

fn simple_median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

fn stat_similarity(a: &HashMap<&str, f64>, b_slice: &[(String, f64)]) -> f64 {
    if a.is_empty() && b_slice.is_empty() {
        return 0.0;
    }
    let mut union: HashSet<&str> = a.keys().copied().collect();
    let mut score_sum = 0.0;
    for (id, vb) in b_slice {
        union.insert(id.as_str());
        if let Some(&va) = a.get(id.as_str()) {
            let va_abs = va.abs();
            let vb_abs = vb.abs();
            if va_abs > 0.0 && vb_abs > 0.0 && va.signum() == vb.signum() {
                let ratio = va_abs.min(vb_abs) / va_abs.max(vb_abs);
                score_sum += ratio;
            }
        }
    }
    if union.is_empty() {
        0.0
    } else {
        score_sum / union.len() as f64
    }
}
