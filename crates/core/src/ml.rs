use crate::classifier::slot_mod_weight;
use crate::estimate::weighted_quantile;
use crate::item::ParsedItem;
use crate::normalizer::NormalizedItemSummary;
use crate::observations::Observation;
use crate::stats::StatDb;
use crate::velocity::ClearedSale;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const FEATURE_DIM: usize = 16;
const NUM_TREES: usize = 12;
const LEARNING_RATE: f64 = 0.25;
const MIN_LEAF_WEIGHT: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SlotGroup {
    Weapon,
    Armour,
    Jewellery,
    Jewel,
}

impl SlotGroup {
    pub fn from_item_class(item_class: &str) -> Self {
        let c = item_class.to_ascii_lowercase();
        if c.contains("jewel") {
            SlotGroup::Jewel
        } else if c.contains("ring") || c.contains("amulet") || c.contains("belt") {
            SlotGroup::Jewellery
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
            SlotGroup::Armour
        }
    }
}

/// Pure-Rust depth-2 regression tree for < 0.2 ms local CPU inference.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StumpNode {
    feature: usize,
    threshold: f64,
    left_val: f64,
    right_val: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotGbdtModel {
    base_pred: f64,
    trees: Vec<StumpNode>,
    res_q25: f64,
    res_q50: f64,
    res_q75: f64,
    sample_count: usize,
}

impl SlotGbdtModel {
    fn predict_log(&self, x: &[f64; FEATURE_DIM]) -> f64 {
        let mut pred = self.base_pred;
        for t in &self.trees {
            let v = if x[t.feature] <= t.threshold {
                t.left_val
            } else {
                t.right_val
            };
            pred += LEARNING_RATE * v;
        }
        pred
    }

    pub fn predict_range(&self, x: &[f64; FEATURE_DIM]) -> (f64, f64, f64, usize) {
        let base = self.predict_log(x);
        let q25 = (base + self.res_q25).exp().saturating_sub_f64();
        let q50 = (base + self.res_q50).exp().saturating_sub_f64();
        let q75 = (base + self.res_q75).exp().saturating_sub_f64();
        (
            q25.max(0.2),
            q50.max(q25).max(0.2),
            q75.max(q50).max(0.2),
            self.sample_count,
        )
    }
}

trait SubOnePos {
    fn saturating_sub_f64(self) -> f64;
}

impl SubOnePos for f64 {
    fn saturating_sub_f64(self) -> f64 {
        (self - 1.0).max(0.1)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalMlModel {
    models: HashMap<(String, SlotGroup), SlotGbdtModel>,
}

impl LocalMlModel {
    /// Trains per-(league, slot) GBDT models on `cleared_sales` (2.0x weight) + `observations` (1.0x weight).
    pub fn train(observations: &[Observation], cleared_sales: &[ClearedSale]) -> Self {
        let mut buckets: HashMap<(String, SlotGroup), Vec<([f64; FEATURE_DIM], f64, f64)>> =
            HashMap::new();

        for obs in observations {
            if !obs.price_ex.is_finite() || obs.price_ex <= 0.0 || !obs.rarity.is_gear() {
                continue;
            }
            let (slot, feat) = extract_stat_slice_features(
                &obs.item_class,
                obs.ilvl,
                obs.corrupted,
                &obs.stats,
            );
            let key = (obs.league.trim().to_ascii_lowercase(), slot);
            buckets
                .entry(key)
                .or_default()
                .push((feat, (1.0 + obs.price_ex).ln(), 1.0));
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
            let key = (sale.league.trim().to_ascii_lowercase(), slot);
            buckets
                .entry(key)
                .or_default()
                .push((feat, (1.0 + sale.price_ex).ln(), 2.0 * sale.sale_confidence.max(0.5)));
        }

        let mut models = HashMap::new();
        for (key, rows) in buckets {
            if rows.len() >= 15 {
                models.insert(key, fit_gbdt(&rows));
            }
        }
        Self { models }
    }

    pub fn predict(
        &self,
        league: &str,
        slot: SlotGroup,
        features: &[f64; FEATURE_DIM],
    ) -> Option<(f64, f64, f64, usize)> {
        let key = (league.trim().to_ascii_lowercase(), slot);
        self.models.get(&key).map(|m| m.predict_range(features))
    }
}

pub fn extract_slot_features(
    item: &ParsedItem,
    norm: &NormalizedItemSummary,
    pseudos: &HashMap<String, f64>,
    stats: &StatDb,
) -> (SlotGroup, [f64; FEATURE_DIM]) {
    let slot = SlotGroup::from_item_class(&item.item_class);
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
        .unwrap_or(0.0);
    x[13] = stats
        .pseudo
        .chaos_res
        .as_ref()
        .and_then(|id| pseudos.get(id))
        .copied()
        .unwrap_or(0.0);
    x[14] = stats
        .pseudo
        .life
        .as_ref()
        .and_then(|id| pseudos.get(id))
        .copied()
        .unwrap_or(0.0);

    let mut weights: Vec<f64> = item
        .mods
        .iter()
        .map(|m| slot_mod_weight(&item.item_class, &m.text, ""))
        .collect();
    weights.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    x[15] = weights.into_iter().take(4).sum();

    (slot, x)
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

    let mut ele_res = 0.0;
    let mut chaos_res = 0.0;
    let mut life = 0.0;
    let mut mod_count = 0.0;

    for (id, v) in stats {
        if !v.is_finite() {
            continue;
        }
        match id.as_str() {
            "__ilvl" => x[0] = *v,
            "__pdps" => x[5] = *v,
            "__edps" => x[6] = *v,
            "__ar" => x[9] = *v,
            "__ev" => x[10] = *v,
            "__es" => x[11] = *v,
            "__dps" => {
                if x[5] == 0.0 && x[6] == 0.0 {
                    x[5] = *v;
                }
            }
            "pseudo.pseudo_total_elemental_resistance" => ele_res = (*v).max(ele_res),
            "pseudo.pseudo_total_chaos_resistance" => chaos_res = (*v).max(chaos_res),
            "pseudo.pseudo_total_life" => life = (*v).max(life),
            "stat_3299347043" | "explicit.stat_3299347043" => life += *v,
            "stat_4220027924"
            | "explicit.stat_4220027924"
            | "stat_3372524247"
            | "explicit.stat_3372524247"
            | "stat_1671376347"
            | "explicit.stat_1671376347" => ele_res += *v,
            "stat_2923486259" | "explicit.stat_2923486259" => chaos_res += *v,
            _ if !id.starts_with("__") => mod_count += 1.0,
            _ => {}
        }
    }
    x[12] = ele_res;
    x[13] = chaos_res;
    x[14] = life;
    x[15] = mod_count * 40.0;
    (slot, x)
}

fn fit_gbdt(rows: &[([f64; FEATURE_DIM], f64, f64)]) -> SlotGbdtModel {
    let total_w: f64 = rows.iter().map(|(_, _, w)| *w).sum::<f64>().max(1e-6);
    let base_pred = rows.iter().map(|(_, y, w)| y * w).sum::<f64>() / total_w;
    let mut preds = vec![base_pred; rows.len()];
    let mut trees = Vec::with_capacity(NUM_TREES);

    for _ in 0..NUM_TREES {
        let mut best_gain = 0.0;
        let mut best_stump: Option<StumpNode> = None;

        for f in 0..FEATURE_DIM {
            let mut vals: Vec<f64> = rows.iter().map(|(x, _, _)| x[f]).collect();
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            if vals.first() == vals.last() {
                continue;
            }
            for q in [0.25, 0.50, 0.75] {
                let idx = ((vals.len() - 1) as f64 * q).round() as usize;
                let thr = vals[idx];
                let (mut lw, mut ls, mut rw, mut rs) = (0.0, 0.0, 0.0, 0.0);
                for (i, (x, y, w)) in rows.iter().enumerate() {
                    let r = y - preds[i];
                    if x[f] <= thr {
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
                let gain = (ls * ls) / lw + (rs * rs) / rw;
                if gain > best_gain {
                    best_gain = gain;
                    best_stump = Some(StumpNode {
                        feature: f,
                        threshold: thr,
                        left_val: ls / lw,
                        right_val: rs / rw,
                    });
                }
            }
        }

        let Some(stump) = best_stump else {
            break;
        };
        for (i, (x, _, _)) in rows.iter().enumerate() {
            let v = if x[stump.feature] <= stump.threshold {
                stump.left_val
            } else {
                stump.right_val
            };
            preds[i] += LEARNING_RATE * v;
        }
        trees.push(stump);
    }

    let mut res_pairs: Vec<(f64, f64)> = rows
        .iter()
        .enumerate()
        .map(|(i, (_, y, w))| (y - preds[i], *w))
        .collect();
    res_pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    SlotGbdtModel {
        base_pred,
        trees,
        res_q25: weighted_quantile(&res_pairs, 0.25),
        res_q50: weighted_quantile(&res_pairs, 0.50),
        res_q75: weighted_quantile(&res_pairs, 0.75),
        sample_count: rows.len(),
    }
}
