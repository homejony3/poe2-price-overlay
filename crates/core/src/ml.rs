use crate::estimate::weighted_quantile;
use crate::item::ParsedItem;
use crate::normalizer::NormalizedItemSummary;
use crate::observations::Observation;
use crate::stats::StatDb;
use crate::trade::Listing;
use crate::velocity::ClearedSale;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const FEATURE_DIM: usize = 20;
pub const FEATURE_NAMES: [&str; FEATURE_DIM] = [
    "Item Level",
    "Open Prefix",
    "Open Suffix",
    "Corrupted",
    "Fractured",
    "Q20 pDPS",
    "eDPS",
    "Crit Chance",
    "Attack Speed",
    "Q20 Armour",
    "Q20 Evasion",
    "Q20 Energy Shield",
    "Elemental Res",
    "Chaos Res",
    "Maximum Life",
    "Movement Speed",
    "+Skill Levels",
    "Spirit",
    "Item Rarity",
    "Chase / Sockets",
];
const NUM_TREES: usize = 20;
const LEARNING_RATE: f64 = 0.20;
const MIN_LEAF_WEIGHT: f64 = 4.0;
const L2_LAMBDA: f64 = 2.0;
const HUBER_DELTA: f64 = 1.0;
const SPLIT_QUANTILES: &[f64] = &[0.125, 0.25, 0.375, 0.50, 0.625, 0.75, 0.875];
const MIN_BUCKET_ROWS: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SlotGroup {
    Weapon,
    BodyArmour,
    Helmet,
    Gloves,
    Boots,
    Offhand,
    Ring,
    Amulet,
    Belt,
    Jewel,
    // Coarse parent fallbacks used only when a fine slot has < 15 samples.
    Armour,
    Jewellery,
    /// Non-gear items (Currency, Gems, Flasks, Charms, etc.) — never scored by gear ML.
    Other,
}

impl SlotGroup {
    pub fn from_item_class(item_class: &str) -> Self {
        let c = item_class.to_ascii_lowercase();
        if c.contains("jewel") {
            SlotGroup::Jewel
        } else if c.contains("ring") {
            SlotGroup::Ring
        } else if c.contains("amulet") {
            SlotGroup::Amulet
        } else if c.contains("belt") {
            SlotGroup::Belt
        } else if c.contains("glove") {
            SlotGroup::Gloves
        } else if c.contains("boot") {
            SlotGroup::Boots
        } else if c.contains("helmet") {
            SlotGroup::Helmet
        } else if c.contains("body armour") {
            SlotGroup::BodyArmour
        } else if c.contains("shield")
            || c.contains("buckler")
            || c.contains("focus")
            || c.contains("foci")
            || c.contains("quiver")
        {
            SlotGroup::Offhand
        } else if c.contains("bow")
            || c.contains("crossbow")
            || c.contains("wand")
            || c.contains("staff")
            || c.contains("stave")
            || c.contains("sceptre")
            || c.contains("sword")
            || c.contains("axe")
            || c.contains("mace")
            || c.contains("spear")
            || c.contains("dagger")
            || c.contains("claw")
            || c.contains("flail")
            || c.contains("talisman")
        {
            SlotGroup::Weapon
        } else {
            SlotGroup::Other
        }
    }

    pub fn parent_fallback(self) -> Option<SlotGroup> {
        match self {
            SlotGroup::BodyArmour
            | SlotGroup::Helmet
            | SlotGroup::Gloves
            | SlotGroup::Boots
            | SlotGroup::Offhand => Some(SlotGroup::Armour),
            SlotGroup::Ring | SlotGroup::Amulet | SlotGroup::Belt => Some(SlotGroup::Jewellery),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SplitNode {
    feature: usize,
    threshold: f64,
    left_val: f64,
    right_val: f64,
}

/// Pure-Rust depth-2 regression tree (up to 4 leaves) for < 0.2 ms local CPU inference.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Depth2Tree {
    feature: usize,
    threshold: f64,
    left_val: f64,
    right_val: f64,
    left_child: Option<SplitNode>,
    right_child: Option<SplitNode>,
}

impl Depth2Tree {
    #[inline]
    fn eval(&self, x: &[f64; FEATURE_DIM]) -> f64 {
        if x[self.feature] <= self.threshold {
            if let Some(ref c) = self.left_child {
                if x[c.feature] <= c.threshold {
                    c.left_val
                } else {
                    c.right_val
                }
            } else {
                self.left_val
            }
        } else if let Some(ref c) = self.right_child {
            if x[c.feature] <= c.threshold {
                c.left_val
            } else {
                c.right_val
            }
        } else {
            self.right_val
        }
    }
}

fn default_zero_feat() -> [f64; FEATURE_DIM] {
    [0.0; FEATURE_DIM]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotGbdtModel {
    base_pred: f64,
    trees: Vec<Depth2Tree>,
    res_q25: f64,
    res_q50: f64,
    res_q75: f64,
    sample_count: usize,
    #[serde(default = "default_zero_feat")]
    mean_feat: [f64; FEATURE_DIM],
}

impl SlotGbdtModel {
    fn predict_log_val(&self, x: &[f64; FEATURE_DIM]) -> f64 {
        let mut pred = self.base_pred;
        for t in &self.trees {
            pred += LEARNING_RATE * t.eval(x);
        }
        pred
    }

    pub fn predict_range(&self, x: &[f64; FEATURE_DIM]) -> (f64, f64, f64, usize) {
        let base = self.predict_log_val(x);
        let q25 = ((base + self.res_q25).exp() - 1.0).max(0.2);
        let q50 = ((base + self.res_q50).exp() - 1.0).max(q25).max(0.2);
        let q75 = ((base + self.res_q75).exp() - 1.0).max(q50).max(0.2);
        (q25, q50, q75, self.sample_count)
    }

    /// Returns top 3 marginal feature contributions `(label, pct_impact)` relative to slot mean.
    pub fn explain(&self, x: &[f64; FEATURE_DIM]) -> Vec<(String, f64)> {
        let base = self.predict_log_val(x);
        let mut drivers = Vec::new();
        for (j, name) in FEATURE_NAMES.iter().enumerate() {
            if (x[j] - self.mean_feat[j]).abs() < 1e-6 {
                continue;
            }
            let mut alt = *x;
            alt[j] = self.mean_feat[j];
            let delta_log = base - self.predict_log_val(&alt);
            let pct = (delta_log.exp() - 1.0) * 100.0;
            if pct.is_finite() && pct.abs() >= 3.0 {
                drivers.push(((*name).to_string(), pct));
            }
        }
        drivers.sort_by(|a, b| {
            b.1.abs()
                .partial_cmp(&a.1.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        drivers.truncate(3);
        drivers
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalMlModel {
    models: HashMap<(String, SlotGroup), SlotGbdtModel>,
}

impl LocalMlModel {
    /// Trains per-(league, fine slot) + coarse fallback depth-2 GBDT models
    /// with Conformalized Quantile Regression (CQR) calibration.
    pub fn train(observations: &[Observation], cleared_sales: &[ClearedSale]) -> Self {
        let now = Utc::now();
        let mut buckets: HashMap<(String, SlotGroup), Vec<([f64; FEATURE_DIM], f64, f64)>> =
            HashMap::new();

        let push_row = |map: &mut HashMap<(String, SlotGroup), Vec<([f64; FEATURE_DIM], f64, f64)>>,
                        league: &str,
                        slot: SlotGroup,
                        feat: [f64; FEATURE_DIM],
                        y: f64,
                        w: f64| {
            let lg = league.trim().to_ascii_lowercase();
            map.entry((lg.clone(), slot))
                .or_default()
                .push((feat, y, w));
            if let Some(parent) = slot.parent_fallback() {
                map.entry((lg, parent)).or_default().push((feat, y, w));
            }
        };

        for obs in observations {
            if !obs.price_ex.is_finite() || obs.price_ex <= 0.0 || !obs.rarity.is_gear() {
                continue;
            }
            let age_days = now
                .signed_duration_since(obs.indexed.unwrap_or(obs.fetched_at))
                .num_hours()
                .max(0) as f64
                / 24.0;
            let recency_w = (-age_days / 7.0).exp().clamp(0.25, 1.0);
            let (slot, feat) = extract_stat_slice_features(
                &obs.item_class,
                obs.ilvl,
                obs.corrupted,
                &obs.stats,
            );
            if slot == SlotGroup::Other {
                continue;
            }
            push_row(
                &mut buckets,
                &obs.league,
                slot,
                feat,
                (1.0 + obs.price_ex).ln(),
                recency_w,
            );
        }

        for sale in cleared_sales {
            if !sale.price_ex.is_finite() || sale.price_ex <= 0.0 || !sale.rarity.is_gear() {
                continue;
            }
            let (slot, feat) = extract_stat_slice_features(
                &sale.item_class,
                sale.ilvl,
                sale.corrupted,
                &sale.stats,
            );
            if slot == SlotGroup::Other {
                continue;
            }
            let w = 2.0 * sale.sale_confidence.max(0.5);
            push_row(
                &mut buckets,
                &sale.league,
                slot,
                feat,
                (1.0 + sale.price_ex).ln(),
                w,
            );
        }

        let mut models = HashMap::new();
        for (key, rows) in buckets {
            if rows.len() >= MIN_BUCKET_ROWS {
                models.insert(key, fit_gbdt(&rows));
            }
        }
        Self { models }
    }

    fn resolve(&self, league: &str, slot: SlotGroup) -> Option<&SlotGbdtModel> {
        if slot == SlotGroup::Other {
            return None;
        }
        let lg = league.trim().to_ascii_lowercase();
        self.models.get(&(lg.clone(), slot)).or_else(|| {
            slot.parent_fallback()
                .and_then(|p| self.models.get(&(lg, p)))
        })
    }

    pub fn predict(
        &self,
        league: &str,
        slot: SlotGroup,
        features: &[f64; FEATURE_DIM],
    ) -> Option<(f64, f64, f64, usize)> {
        self.resolve(league, slot)
            .map(|m| m.predict_range(features))
    }

    /// Returns `(log1p_price_pred, sample_count)` for Hedonic Residual Comp delta adjustments.
    pub fn predict_log(
        &self,
        league: &str,
        slot: SlotGroup,
        features: &[f64; FEATURE_DIM],
    ) -> Option<(f64, usize)> {
        self.resolve(league, slot)
            .map(|m| (m.predict_log_val(features), m.sample_count))
    }

    /// Returns top 3 `(feature_label, pct_impact)` drivers for the local GBDT prediction.
    pub fn explain(
        &self,
        league: &str,
        slot: SlotGroup,
        features: &[f64; FEATURE_DIM],
    ) -> Vec<(String, f64)> {
        self.resolve(league, slot)
            .map(|m| m.explain(features))
            .unwrap_or_default()
    }
}

/// Canonical mod-line summary shared across parser/trade/ML so training matches inference 1:1.
/// Returns `(ele_res, chaos_res, life, ms, skills, spirit, rarity_iir, chase_score)`.
pub fn summarize_mod_lines(lines: &[String], sockets: u32) -> (f64, f64, f64, f64, f64, f64, f64, f64) {
    let mut ele_res: f64 = 0.0;
    let mut chaos_res: f64 = 0.0;
    let mut life: f64 = 0.0;
    let mut ms: f64 = 0.0;
    let mut skills: f64 = 0.0;
    let mut spirit = 0.0;
    let mut rarity_iir = 0.0;
    let mut chase = sockets as f64 * 10.0;

    for raw in lines {
        for line in raw.lines() {
            let l = line.trim().to_ascii_lowercase();
            let Some(v) = first_number(&l) else {
                continue;
            };
            if l.contains("to level of ") {
                skills = skills.max(v);
            } else if l.contains("movement speed") {
                ms = ms.max(v);
            } else if l.contains("to spirit") {
                spirit += v;
            } else if l.contains("rarity of items found") {
                rarity_iir += v;
            } else if l.contains("increased attack speed") || l.contains("increased cast speed") {
                chase += v;
            } else if l.contains("critical")
                && (l.contains("chance") || l.contains("bonus") || l.contains("multiplier"))
            {
                chase += v * 0.6;
            } else if l.contains("additional arrow") || l.contains("additional projectile") {
                chase += v * 40.0;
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
            }
        }
    }
    (ele_res, chaos_res, life, ms, skills, spirit, rarity_iir, chase)
}

pub fn first_number_pub(s: &str) -> Option<f64> {
    first_number(s)
}

fn first_number(s: &str) -> Option<f64> {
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

pub fn extract_slot_features(
    item: &ParsedItem,
    norm: &NormalizedItemSummary,
    pseudos: &HashMap<String, f64>,
    stats: &StatDb,
) -> (SlotGroup, [f64; FEATURE_DIM]) {
    let slot = SlotGroup::from_item_class(&item.item_class);
    let mod_lines: Vec<String> = item.mods.iter().map(|m| m.text.clone()).collect();
    let (ele_m, ch_m, life_m, ms, skills, spirit, iir, chase) =
        summarize_mod_lines(&mod_lines, item.sockets);

    let mut x = [0.0; FEATURE_DIM];
    x[0] = item.ilvl.unwrap_or(0) as f64;
    x[1] = item.open_prefixes as f64;
    x[2] = item.open_suffixes as f64;
    x[3] = if item.corrupted { 1.0 } else { 0.0 };
    x[4] = if item.is_fractured { 1.0 } else { 0.0 };
    x[5] = norm.q20_pdps.unwrap_or(0.0);
    x[6] = norm.q20_edps.unwrap_or(0.0);
    x[7] = item
        .weapon_props
        .as_ref()
        .and_then(|w| w.crit_chance)
        .unwrap_or(0.0);
    x[8] = item.weapon_props.as_ref().and_then(|w| w.aps).unwrap_or(0.0);
    x[9] = norm.q20_ar.unwrap_or(0.0);
    x[10] = norm.q20_ev.unwrap_or(0.0);
    x[11] = norm.q20_es.unwrap_or(0.0);
    x[12] = stats
        .pseudo
        .total_ele_res
        .as_ref()
        .and_then(|id| pseudos.get(id))
        .copied()
        .unwrap_or(ele_m);
    x[13] = stats
        .pseudo
        .chaos_res
        .as_ref()
        .and_then(|id| pseudos.get(id))
        .copied()
        .unwrap_or(ch_m);
    x[14] = stats
        .pseudo
        .life
        .as_ref()
        .and_then(|id| pseudos.get(id))
        .copied()
        .unwrap_or(life_m);
    x[15] = ms;
    x[16] = skills;
    x[17] = spirit;
    x[18] = iir;
    x[19] = chase;

    (slot, x)
}

/// Extracts the exact same 20 canonical features from a fetched Trade2 `Listing`.
pub fn extract_listing_features(
    item_class: &str,
    listing: &Listing,
) -> (SlotGroup, [f64; FEATURE_DIM]) {
    let s = &listing.item_summary;
    extract_stat_slice_features(item_class, s.ilvl, s.corrupted, &listing.stat_values)
}

fn extract_stat_slice_features(
    item_class: &str,
    ilvl: Option<u32>,
    corrupted: bool,
    stats: &[(String, f64)],
) -> (SlotGroup, [f64; FEATURE_DIM]) {
    let slot = SlotGroup::from_item_class(item_class);
    let mut x = [0.0; FEATURE_DIM];
    x[0] = ilvl.unwrap_or(0) as f64;
    x[3] = if corrupted { 1.0 } else { 0.0 };

    let mut ele_res: f64 = 0.0;
    let mut chaos_res: f64 = 0.0;
    let mut life: f64 = 0.0;
    let mut raw_ele_sum = 0.0;
    let mut raw_chaos_sum = 0.0;
    let mut raw_life_sum = 0.0;

    for (id, v) in stats {
        if !v.is_finite() {
            continue;
        }
        match id.as_str() {
            "__ilvl" => x[0] = *v,
            "__open_p" => x[1] = *v,
            "__open_s" => x[2] = *v,
            "__fractured" => x[4] = *v,
            "__pdps" => x[5] = *v,
            "__edps" => x[6] = *v,
            "__crit" => x[7] = *v,
            "__aps" => x[8] = *v,
            "__ar" => x[9] = *v,
            "__ev" => x[10] = *v,
            "__es" => x[11] = *v,
            "__dps" => {
                if x[5] == 0.0 && x[6] == 0.0 {
                    x[5] = *v;
                }
            }
            "__ele_res" | "pseudo.pseudo_total_elemental_resistance" => ele_res = ele_res.max(*v),
            "__chaos_res" | "pseudo.pseudo_total_chaos_resistance" => chaos_res = chaos_res.max(*v),
            "__life" | "pseudo.pseudo_total_life" => life = life.max(*v),
            "__ms" => x[15] = x[15].max(*v),
            "__skills" => x[16] = x[16].max(*v),
            "__spirit" => x[17] = x[17].max(*v),
            "__rarity" => x[18] = x[18].max(*v),
            "__chase" => x[19] = x[19].max(*v),
            "stat_3299347043" | "explicit.stat_3299347043" => raw_life_sum += *v,
            "stat_4220027924"
            | "explicit.stat_4220027924"
            | "stat_3372524247"
            | "explicit.stat_3372524247"
            | "stat_1671376347"
            | "explicit.stat_1671376347" => raw_ele_sum += *v,
            "stat_2923486259" | "explicit.stat_2923486259" => raw_chaos_sum += *v,
            _ => {}
        }
    }
    x[12] = if ele_res > 0.0 { ele_res } else { raw_ele_sum };
    x[13] = if chaos_res > 0.0 {
        chaos_res
    } else {
        raw_chaos_sum
    };
    x[14] = if life > 0.0 { life } else { raw_life_sum };
    (slot, x)
}

fn find_best_split(
    rows: &[([f64; FEATURE_DIM], f64, f64)],
    indices: &[usize],
    residuals: &[f64],
) -> Option<SplitNode> {
    if indices.len() < (MIN_LEAF_WEIGHT as usize) * 2 {
        return None;
    }
    let mut best_gain = 1e-4;
    let mut best: Option<SplitNode> = None;

    for f in 0..FEATURE_DIM {
        let mut vals: Vec<f64> = indices.iter().map(|&i| rows[i].0[f]).collect();
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if vals.first() == vals.last() {
            continue;
        }
        let mut prev_thr = f64::NAN;
        for &q in SPLIT_QUANTILES {
            let idx = ((vals.len() - 1) as f64 * q).round() as usize;
            let thr = vals[idx];
            if (thr - prev_thr).abs() <= 1e-12 {
                continue;
            }
            prev_thr = thr;
            let (mut lw, mut ls, mut rw, mut rs) = (0.0, 0.0, 0.0, 0.0);
            for &i in indices {
                let w = rows[i].2;
                let r = residuals[i];
                if rows[i].0[f] <= thr {
                    lw += w;
                    ls += w * r;
                } else {
                    rw += w;
                    rs += w * r;
                }
            }
            if lw < MIN_LEAF_WEIGHT || rw < MIN_LEAF_WEIGHT {
                continue;
            }
            let gain = (ls * ls) / (lw + L2_LAMBDA) + (rs * rs) / (rw + L2_LAMBDA);
            if gain > best_gain {
                best_gain = gain;
                best = Some(SplitNode {
                    feature: f,
                    threshold: thr,
                    left_val: ls / (lw + L2_LAMBDA),
                    right_val: rs / (rw + L2_LAMBDA),
                });
            }
        }
    }
    best
}

fn fit_gbdt(rows: &[([f64; FEATURE_DIM], f64, f64)]) -> SlotGbdtModel {
    // Deterministic 80/20 calibration split for Conformalized Quantile Regression (CQR).
    let use_cqr = rows.len() >= 25;
    let mut train_rows = Vec::with_capacity(rows.len());
    let mut cal_rows = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        if use_cqr && i % 5 == 0 {
            cal_rows.push(*r);
        } else {
            train_rows.push(*r);
        }
    }
    if train_rows.len() < 10 {
        train_rows = rows.to_vec();
        cal_rows.clear();
    }

    let total_w: f64 = train_rows.iter().map(|(_, _, w)| *w).sum::<f64>().max(1e-6);
    let mut mean_feat = [0.0; FEATURE_DIM];
    for (x, _, w) in &train_rows {
        for j in 0..FEATURE_DIM {
            mean_feat[j] += x[j] * w;
        }
    }
    for v in &mut mean_feat {
        *v /= total_w;
    }
    let base_pred = train_rows.iter().map(|(_, y, w)| y * w).sum::<f64>() / total_w;
    let mut preds = vec![base_pred; train_rows.len()];
    let mut trees = Vec::with_capacity(NUM_TREES);
    let all_idx: Vec<usize> = (0..train_rows.len()).collect();

    for _ in 0..NUM_TREES {
        let residuals: Vec<f64> = train_rows
            .iter()
            .enumerate()
            .map(|(i, (_, y, _))| (y - preds[i]).clamp(-HUBER_DELTA, HUBER_DELTA))
            .collect();
        let Some(root) = find_best_split(&train_rows, &all_idx, &residuals) else {
            break;
        };
        let (mut left_idx, mut right_idx) = (Vec::new(), Vec::new());
        for &i in &all_idx {
            if train_rows[i].0[root.feature] <= root.threshold {
                left_idx.push(i);
            } else {
                right_idx.push(i);
            }
        }
        let left_child = find_best_split(&train_rows, &left_idx, &residuals);
        let right_child = find_best_split(&train_rows, &right_idx, &residuals);

        let tree = Depth2Tree {
            feature: root.feature,
            threshold: root.threshold,
            left_val: root.left_val,
            right_val: root.right_val,
            left_child,
            right_child,
        };
        for (i, (x, _, _)) in train_rows.iter().enumerate() {
            preds[i] += LEARNING_RATE * tree.eval(x);
        }
        trees.push(tree);
    }

    let mut res_pairs: Vec<(f64, f64)> = train_rows
        .iter()
        .enumerate()
        .map(|(i, (_, y, w))| (y - preds[i], *w))
        .collect();
    res_pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    let mut res_q25 = weighted_quantile(&res_pairs, 0.25);
    let res_q50 = weighted_quantile(&res_pairs, 0.50);
    let mut res_q75 = weighted_quantile(&res_pairs, 0.75);

    // Conformalized Quantile Regression (Romano et al. 2019) for finite-sample coverage.
    if !cal_rows.is_empty() {
        let mut scores: Vec<f64> = cal_rows
            .iter()
            .map(|(x, y, _)| {
                let mut p = base_pred;
                for t in &trees {
                    p += LEARNING_RATE * t.eval(x);
                }
                ((p + res_q25) - y).max(y - (p + res_q75))
            })
            .collect();
        scores.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n_cal = scores.len() as f64;
        let level = (0.50 * (1.0 + 1.0 / n_cal)).clamp(0.0, 1.0);
        let q_idx = ((level * n_cal).ceil() as usize)
            .saturating_sub(1)
            .min(scores.len() - 1);
        let q_cqr = scores[q_idx].max(0.0);
        res_q25 -= q_cqr;
        res_q75 += q_cqr;
    }

    SlotGbdtModel {
        base_pred,
        trees,
        res_q25,
        res_q50,
        res_q75,
        sample_count: rows.len(),
        mean_feat,
    }
}
