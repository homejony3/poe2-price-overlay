use crate::trade::BuyoutKind;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Confidence {
    High,
    Medium,
    Low,
    None,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Confidence::High => "High",
            Confidence::Medium => "Medium",
            Confidence::Low => "Low",
            Confidence::None => "None",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceEstimate {
    pub quick_sell_ex: f64,
    #[serde(default)]
    pub fair_low_ex: f64,
    pub list_price_ex: f64,
    pub high_ex: f64,
    pub n_raw: usize,
    pub n_used: usize,
    pub confidence: Confidence,
    #[serde(default)]
    pub confidence_pct: u8,
    #[serde(default)]
    pub stale_count: usize,
    pub notes: Vec<String>,
}

impl PriceEstimate {
    pub fn empty(n_raw: usize, note: impl Into<String>) -> Self {
        Self {
            quick_sell_ex: 0.0,
            fair_low_ex: 0.0,
            list_price_ex: 0.0,
            high_ex: 0.0,
            n_raw,
            n_used: 0,
            confidence: Confidence::None,
            confidence_pct: 0,
            stale_count: 0,
            notes: vec![note.into()],
        }
    }

    pub fn from_single(price_ex: f64, note: impl Into<String>) -> Self {
        Self {
            quick_sell_ex: price_ex,
            fair_low_ex: price_ex,
            list_price_ex: price_ex,
            high_ex: price_ex,
            n_raw: 1,
            n_used: 1,
            confidence: Confidence::High,
            confidence_pct: 95,
            stale_count: 0,
            notes: vec![note.into()],
        }
    }
}

/// Minimal input required for statistical price estimation.
#[derive(Debug, Clone)]
pub struct ListingSample {
    pub price_ex: Option<f64>,
    pub indexed: Option<DateTime<Utc>>,
    pub account: String,
    pub buyout_kind: BuyoutKind,
    pub similarity_weight: f64,
}

/// Robust price estimation:
/// 1. Drop missing/non-positive/unconvertible prices.
/// 2. Deduplicate by account (keep cheapest listing per seller).
/// 3. Anti-price-fixing: drop lowest listings > 35% below median of #3..#10.
/// 4. Combined weighting: buyout_weight * time_decay_weight (relaxed on scarce high-value items).
/// 5. Outputs: fair_low_ex (q25), list_price_ex (q50), high_ex (q75), quick_sell (~7.5% below #3..#8 cluster).
/// 6. Confidence score (0..100%) from sample size, IQR spread, and listing freshness.
pub fn estimate(samples: &[ListingSample], now: DateTime<Utc>) -> PriceEstimate {
    let n_raw = samples.len();
    let mut notes = Vec::new();

    // 1. Valid positive prices only.
    let valid: Vec<&ListingSample> = samples
        .iter()
        .filter(|s| {
            s.price_ex
                .map(|p| p.is_finite() && p > 0.0)
                .unwrap_or(false)
        })
        .collect();

    if valid.is_empty() {
        return PriceEstimate::empty(n_raw, "No priced listings found.");
    }

    // 2. Quality-aware seller dedupe (prefer higher buyout*similarity, break ties by lower price).
    let mut per_account: HashMap<String, &ListingSample> = HashMap::new();
    let mut anon_kept = Vec::new();
    for s in valid {
        let acct = s.account.trim().to_ascii_lowercase();
        let price = s.price_ex.unwrap();
        let quality = s.buyout_kind.weight() * s.similarity_weight.clamp(0.15, 1.0);
        if acct.is_empty() {
            anon_kept.push(s);
            continue;
        }
        match per_account.get(&acct) {
            Some(existing) => {
                let ex_q =
                    existing.buyout_kind.weight() * existing.similarity_weight.clamp(0.15, 1.0);
                if quality > ex_q + 1e-6
                    || ((quality - ex_q).abs() <= 1e-6 && price < existing.price_ex.unwrap())
                {
                    per_account.insert(acct, s);
                }
            }
            None => {
                per_account.insert(acct, s);
            }
        }
    }

    let mut deduped: Vec<&ListingSample> = per_account.into_values().collect();
    deduped.extend(anon_kept);
    let dropped_dupes = n_raw.saturating_sub(deduped.len());
    if dropped_dupes > 0 {
        notes.push(format!(
            "deduped {} duplicate/unpriced listings",
            dropped_dupes
        ));
    }

    deduped.sort_by(|a, b| {
        a.price_ex
            .unwrap()
            .total_cmp(&b.price_ex.unwrap())
            .then_with(|| a.buyout_kind.weight().total_cmp(&b.buyout_kind.weight()))
            .then_with(|| a.similarity_weight.total_cmp(&b.similarity_weight))
            .then_with(|| a.indexed.cmp(&b.indexed))
            .then_with(|| a.account.cmp(&b.account))
    });

    // 3. Generalized low price-fixer trim + extreme upper-tail dreamer trim.
    let filtered: Vec<&ListingSample> = if deduped.len() >= 4 {
        let n = deduped.len();
        let lo_idx = (n / 5).min(2);
        let hi_idx = n.min(10);
        let cluster_prices: Vec<f64> = deduped[lo_idx..hi_idx]
            .iter()
            .map(|s| s.price_ex.unwrap())
            .collect();
        let m = simple_median(&cluster_prices);
        let low_floor = 0.60 * m;
        let max_low_drop = (n / 3).min(3);
        let mut dropped_low = 0usize;
        let mut after_low: Vec<&ListingSample> = Vec::with_capacity(n);
        for s in &deduped {
            if dropped_low < max_low_drop && s.price_ex.unwrap() < low_floor {
                dropped_low += 1;
            } else {
                after_low.push(*s);
            }
        }
        if dropped_low > 0 {
            notes.push(format!("removed {} suspicious low listings", dropped_low));
        }
        // Extreme upper-tail dreamer trim (> 5x cluster median).
        let mut dropped_high = 0usize;
        if after_low.len() >= 6 {
            let max_high_drop = (after_low.len() / 4).min(2);
            let high_cap = 5.0 * m;
            while dropped_high < max_high_drop {
                if let Some(last) = after_low.last() {
                    if last.price_ex.unwrap() > high_cap {
                        after_low.pop();
                        dropped_high += 1;
                        continue;
                    }
                }
                break;
            }
            if dropped_high > 0 {
                notes.push(format!("trimmed {} extreme high listing(s)", dropped_high));
            }
        }
        if after_low.is_empty() {
            deduped
        } else {
            after_low
        }
    } else if deduped.len() == 3 {
        let top_prices: Vec<f64> = deduped.iter().map(|s| s.price_ex.unwrap()).collect();
        let m = simple_median(&top_prices);
        let floor = 0.35 * m;
        let kept: Vec<&ListingSample> = deduped
            .iter()
            .copied()
            .filter(|s| s.price_ex.unwrap() >= floor)
            .collect();
        let removed = deduped.len().saturating_sub(kept.len());
        if removed > 0 {
            notes.push(format!("removed {} suspicious low listings", removed));
        }
        if kept.is_empty() {
            deduped
        } else {
            kept
        }
    } else {
        deduped
    };

    let n_used = filtered.len();
    if n_used == 0 {
        return PriceEstimate::empty(n_raw, "All listings were filtered out.");
    }

    let raw_med = simple_median(
        &filtered
            .iter()
            .map(|s| s.price_ex.unwrap())
            .collect::<Vec<_>>(),
    );
    let scarce_high_value = n_used < 5 && raw_med >= 100.0;

    // 4. Combined weighting: buyout_weight * time_decay_weight.
    let mut stale_count = 0usize;
    let mut pairs: Vec<(f64, f64)> = filtered
        .iter()
        .map(|s| {
            let price = s.price_ex.unwrap();
            let mut time_w: f64 = match s.indexed {
                Some(ts) => {
                    let age = now.signed_duration_since(ts);
                    if age < Duration::hours(2) {
                        1.0
                    } else if age < Duration::hours(24) {
                        0.85
                    } else if age < Duration::days(3) {
                        0.50
                    } else {
                        stale_count += 1;
                        0.25
                    }
                }
                None => 0.70,
            };
            if scarce_high_value {
                time_w = time_w.max(0.75);
            }
            let sim_w = s.similarity_weight.clamp(0.15, 1.0);
            let w = (s.buyout_kind.weight() * time_w * sim_w).max(0.05);
            (price, w)
        })
        .collect();

    pairs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

    // 5. Weighted quantiles & quick-sell cluster.
    let fair_low_ex = weighted_quantile(&pairs, 0.25);
    let list_price_ex = weighted_quantile(&pairs, 0.50);
    let high_ex = weighted_quantile(&pairs, 0.75);
    let quick_cluster = if pairs.len() >= 4 {
        &pairs[1..pairs.len().min(8)]
    } else {
        &pairs[..]
    };
    let cluster_med = weighted_quantile(quick_cluster, 0.50);
    let mut quick_sell_ex = (cluster_med * 0.925).min(list_price_ex).max(0.1);

    // 5b. Stale-market ("dreamer") discount when median listing age >= 48h.
    let mut ages_hours: Vec<f64> = filtered
        .iter()
        .filter_map(|s| {
            s.indexed
                .map(|ts| now.signed_duration_since(ts).num_minutes().max(0) as f64 / 60.0)
        })
        .collect();
    if ages_hours.len() >= 2 && !scarce_high_value {
        ages_hours.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med_age_h = simple_median(&ages_hours);
        if med_age_h >= 48.0 {
            let disc = if med_age_h >= 120.0 {
                0.78
            } else if med_age_h >= 72.0 {
                0.83
            } else {
                0.88
            };
            quick_sell_ex = (quick_sell_ex * disc).min(fair_low_ex).max(0.1);
            notes.push(format!(
                "Stale market (median {:.0}h old) — undercut to sell",
                med_age_h
            ));
        }
    }

    // 6. Confidence level & percentage via effective sample size (N_eff), log-width, and freshness.
    let sum_w: f64 = pairs.iter().map(|(_, w)| *w).sum();
    let sum_w2: f64 = pairs.iter().map(|(_, w)| w * w).sum::<f64>().max(1e-9);
    let n_eff = if sum_w > 0.0 {
        (sum_w * sum_w) / sum_w2
    } else {
        0.0
    };
    let log_width = (high_ex / fair_low_ex.max(1e-6)).max(1.0).ln();
    let spread = if list_price_ex > 0.0 {
        (high_ex - fair_low_ex) / list_price_ex
    } else {
        f64::INFINITY
    };
    let known_sellers = filtered
        .iter()
        .filter(|sample| !sample.account.trim().is_empty())
        .count();
    let seller_coverage = known_sellers as f64 / n_used as f64;
    let mean_similarity = filtered
        .iter()
        .map(|sample| sample.similarity_weight.clamp(0.15, 1.0))
        .sum::<f64>()
        / n_used as f64;
    let fresh_count = filtered
        .iter()
        .filter(|sample| {
            sample
                .indexed
                .is_some_and(|at| at <= now && now - at <= Duration::days(3))
        })
        .count();
    let fresh_fraction = fresh_count as f64 / n_used as f64;
    let sample_score = (n_eff / 10.0).clamp(0.0, 1.0) * seller_coverage;
    let spread_score = (1.0 - (log_width / 1.4)).clamp(0.0, 1.0);
    let mut conf_pct = ((0.35 * sample_score
        + 0.25 * spread_score
        + 0.20 * fresh_fraction
        + 0.20 * mean_similarity)
        * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;

    let mut confidence = if n_eff >= 7.0
        && log_width < 0.65
        && known_sellers >= 7
        && fresh_fraction >= 0.60
        && mean_similarity >= 0.72
    {
        Confidence::High
    } else if known_sellers >= 3 && mean_similarity >= 0.50 && (n_eff >= 3.5 || n_used >= 5) {
        Confidence::Medium
    } else if n_used >= 1 {
        Confidence::Low
    } else {
        Confidence::None
    };

    if n_used == 1 {
        conf_pct = conf_pct.min(25);
        confidence = Confidence::Low;
        notes.push("Only 1 listing found — too few comps for a reliable price".to_string());
    } else if n_used == 2 {
        conf_pct = conf_pct.min(38);
        confidence = Confidence::Low;
        notes.push("Only 2 listings found — sample too small for a reliable price".to_string());
    } else if n_used <= 4 {
        if confidence == Confidence::High {
            confidence = Confidence::Medium;
        }
        conf_pct = conf_pct.min(62);
        notes.push(format!(
            "Small sample ({} comps) — verify in Compare or try Broad",
            n_used
        ));
    }

    if n_used >= 8 && spread >= 0.6 {
        notes.push(format!("wide price spread (IQR/median = {:.2})", spread));
    }
    if stale_count > 0 {
        notes.push(format!("{} stale listing(s) (>72h)", stale_count));
    }
    if mean_similarity < 0.72 {
        notes.push("Comparable items have a different stat mix".into());
    }
    if known_sellers < n_used {
        notes.push(format!(
            "{known_sellers} identifiable sellers across {n_used} comparables"
        ));
    }

    PriceEstimate {
        quick_sell_ex,
        fair_low_ex,
        list_price_ex,
        high_ex,
        n_raw,
        n_used,
        confidence,
        confidence_pct: conf_pct,
        stale_count,
        notes,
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

/// Computes linearly interpolated weighted quantile q in [0, 1] over price-sorted `(value, weight)` pairs.
pub fn weighted_quantile(sorted_pairs: &[(f64, f64)], q: f64) -> f64 {
    if sorted_pairs.is_empty() {
        return 0.0;
    }
    if sorted_pairs.len() == 1 {
        return sorted_pairs[0].0;
    }
    let total_w: f64 = sorted_pairs.iter().map(|(_, w)| (*w).max(0.0)).sum();
    if total_w <= 0.0 {
        return sorted_pairs[0].0;
    }
    let target = q.clamp(0.0, 1.0);
    let mut cum = 0.0;
    let mut prev_pos = 0.0;
    let mut prev_val = sorted_pairs[0].0;
    for (i, group) in sorted_pairs.chunk_by(|a, b| a.0 == b.0).enumerate() {
        let val = group[0].0;
        let w_pos = group.iter().map(|(_, weight)| weight.max(0.0)).sum::<f64>();
        // A tie occupies the same percentile interval as equally weighted
        // samples sharing its combined weight. Interpolation only crosses prices.
        let half_sample = 0.5 * w_pos / group.len() as f64;
        let first_pos = (cum + half_sample) / total_w;
        let last_pos = (cum + w_pos - half_sample) / total_w;
        if i == 0 && target <= first_pos {
            return val;
        }
        if target <= first_pos {
            let span = (first_pos - prev_pos).max(1e-12);
            let t = ((target - prev_pos) / span).clamp(0.0, 1.0);
            return prev_val + t * (val - prev_val);
        }
        if target <= last_pos {
            return val;
        }
        prev_pos = last_pos;
        prev_val = val;
        cum += w_pos;
    }
    sorted_pairs.last().unwrap().0
}

/// Formats an Exalted Orb value with its Divine Orb equivalent (and vice versa).
pub fn format_price(ex: f64, divine_in_ex: Option<f64>) -> String {
    if !ex.is_finite() || ex <= 0.0 {
        return "—".to_string();
    }
    let fmt_ex = |v: f64| {
        if v < 10.0 {
            format!("{:.1} ex", v)
        } else {
            format!("{} ex", v.round() as i64)
        }
    };
    match divine_in_ex.filter(|d| d.is_finite() && *d > 0.0) {
        Some(div_ex) if ex >= div_ex => {
            let divs = ex / div_ex;
            format!("{:.1} div ({})", divs, fmt_ex(ex))
        }
        Some(div_ex) => {
            let divs = ex / div_ex;
            if divs >= 0.05 {
                format!("{} ({:.2} div)", fmt_ex(ex), divs)
            } else {
                fmt_ex(ex)
            }
        }
        None => fmt_ex(ex),
    }
}

/// Compact formatter for tables.
pub fn format_price_short(ex: f64, divine_in_ex: Option<f64>) -> String {
    if !ex.is_finite() || ex <= 0.0 {
        return "—".to_string();
    }
    match divine_in_ex.filter(|d| d.is_finite() && *d > 0.0) {
        Some(div_ex) if ex >= div_ex => format!("{:.1} div", ex / div_ex),
        _ if ex < 10.0 => format!("{:.1} ex", ex),
        _ => format!("{} ex", ex.round() as i64),
    }
}

/// Returns true when a mid-tier Exalted value should be displayed primarily in Chaos Orbs
/// (below 1 Divine, Chaos worth >= 2 ex, and price >= max(3 * chaos_in_ex, 30 ex)).
pub fn should_display_chaos(ex: f64, divine_in_ex: Option<f64>, chaos_in_ex: Option<f64>) -> bool {
    if !ex.is_finite() || ex <= 0.0 {
        return false;
    }
    if let Some(d) = divine_in_ex.filter(|d| d.is_finite() && *d > 0.0) {
        if ex >= d {
            return false;
        }
    }
    if let Some(c) = chaos_in_ex.filter(|c| c.is_finite() && *c >= 2.0) {
        return ex >= (c * 3.0).max(30.0);
    }
    false
}

/// Formats a price in the currency PoE 2 players actually list in: Exalted (<30 ex / <3 c),
/// Chaos (mid-tier up to 1 div, with Exalted in parens), or Divine (>= 1 div, with Exalted in parens).
pub fn format_price_market(ex: f64, divine_in_ex: Option<f64>, chaos_in_ex: Option<f64>) -> String {
    if !ex.is_finite() || ex <= 0.0 {
        return "—".to_string();
    }
    if should_display_chaos(ex, divine_in_ex, chaos_in_ex) {
        let c = ex / chaos_in_ex.unwrap();
        let c_str = if c < 10.0 {
            format!("{:.1} c", c)
        } else {
            format!("{} c", c.round() as i64)
        };
        return format!("{} ({} ex)", c_str, ex.round() as i64);
    }
    format_price(ex, divine_in_ex)
}

/// Compact market formatter for KPI tiles, tables, and History: `12 ex`, `15 c`, `1.2 div`.
pub fn format_price_short_market(
    ex: f64,
    divine_in_ex: Option<f64>,
    chaos_in_ex: Option<f64>,
) -> String {
    if !ex.is_finite() || ex <= 0.0 {
        return "—".to_string();
    }
    if should_display_chaos(ex, divine_in_ex, chaos_in_ex) {
        let c = ex / chaos_in_ex.unwrap();
        return if c < 10.0 {
            format!("{:.1} c", c)
        } else {
            format!("{} c", c.round() as i64)
        };
    }
    format_price_short(ex, divine_in_ex)
}

fn fmt_cur_val(val: f64, unit: &str) -> String {
    if val >= 100.0 {
        format!("{} {}", val.round() as i64, unit)
    } else if val >= 10.0 {
        format!("{:.1} {}", val, unit)
    } else {
        format!("{:.2} {}", val, unit)
    }
}

/// Multi-line hover tooltip showing Exalted, Chaos, and Divine equivalents.
pub fn format_price_tooltip(
    ex: f64,
    divine_in_ex: Option<f64>,
    chaos_in_ex: Option<f64>,
) -> String {
    if !ex.is_finite() || ex <= 0.0 {
        return String::new();
    }
    let mut lines = vec![format!("Exalted: {}", fmt_cur_val(ex, "ex"))];
    if let Some(c_ex) = chaos_in_ex.filter(|c| c.is_finite() && *c > 0.0) {
        lines.push(format!("Chaos: {}", fmt_cur_val(ex / c_ex, "c")));
    }
    if let Some(d_ex) = divine_in_ex.filter(|d| d.is_finite() && *d > 0.0) {
        lines.push(format!("Divine: {}", fmt_cur_val(ex / d_ex, "div")));
    }
    lines.join("\n")
}

/// Multi-line hover tooltip showing a price range in Exalted, Chaos, and Divine equivalents.
pub fn format_range_tooltip(
    lo_ex: f64,
    hi_ex: f64,
    divine_in_ex: Option<f64>,
    chaos_in_ex: Option<f64>,
) -> String {
    if !lo_ex.is_finite() || lo_ex <= 0.0 || !hi_ex.is_finite() || hi_ex <= lo_ex {
        return format_price_tooltip(lo_ex, divine_in_ex, chaos_in_ex);
    }
    let mut lines = vec![format!(
        "Exalted: {} – {}",
        fmt_cur_val(lo_ex, "ex"),
        fmt_cur_val(hi_ex, "ex")
    )];
    if let Some(c_ex) = chaos_in_ex.filter(|c| c.is_finite() && *c > 0.0) {
        lines.push(format!(
            "Chaos: {} – {}",
            fmt_cur_val(lo_ex / c_ex, "c"),
            fmt_cur_val(hi_ex / c_ex, "c")
        ));
    }
    if let Some(d_ex) = divine_in_ex.filter(|d| d.is_finite() && *d > 0.0) {
        lines.push(format!(
            "Divine: {} – {}",
            fmt_cur_val(lo_ex / d_ex, "div"),
            fmt_cur_val(hi_ex / d_ex, "div")
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_combines_tied_asks_independently_of_input_order() {
        let now = DateTime::from_timestamp(1_798_283_628, 0).unwrap();
        let samples = [
            (69.6996, 0.6, "first"),
            (69.6996, 0.8, "second"),
            (181.21896, 1.0, "third"),
        ]
        .map(|(price, weight, account)| ListingSample {
            price_ex: Some(price),
            indexed: Some(now),
            account: account.into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: weight,
        });
        let result = estimate(&samples, now);
        assert!((result.list_price_ex - 89.379487059).abs() < 1e-6);
        assert_eq!(result.n_used, 3);
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let reordered = order.map(|idx| samples[idx].clone());
            assert_eq!(estimate(&reordered, now), result);
        }
    }
}
