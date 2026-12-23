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
    pub list_price_ex: f64,
    pub high_ex: f64,
    pub n_raw: usize,
    pub n_used: usize,
    pub confidence: Confidence,
    pub notes: Vec<String>,
}

impl PriceEstimate {
    pub fn empty(n_raw: usize, note: impl Into<String>) -> Self {
        Self {
            quick_sell_ex: 0.0,
            list_price_ex: 0.0,
            high_ex: 0.0,
            n_raw,
            n_used: 0,
            confidence: Confidence::None,
            notes: vec![note.into()],
        }
    }

    pub fn from_single(price_ex: f64, note: impl Into<String>) -> Self {
        Self {
            quick_sell_ex: price_ex,
            list_price_ex: price_ex,
            high_ex: price_ex,
            n_raw: 1,
            n_used: 1,
            confidence: Confidence::High,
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
}

/// Robust price estimation:
/// 1. Drop missing/non-positive/unconvertible prices.
/// 2. Deduplicate by account (keep cheapest listing per seller).
/// 3. Anti-bait filter: median `m` of cheapest 10 remaining; drop listings < 0.35 * m.
/// 4. Time-decay weighting: <24h => 1.0, <3d => 0.7, older => 0.4.
/// 5. Weighted quantiles: quick_sell=q15, list_price=q30, high=q75.
/// 6. Confidence from sample count and relative IQR spread.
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

    // 2. Dedupe by account (case-insensitive); keep cheapest listing per seller.
    let mut per_account: HashMap<String, &ListingSample> = HashMap::new();
    let mut anon_idx = 0usize;
    let mut anon_kept = Vec::new();
    for s in valid {
        let acct = s.account.trim().to_ascii_lowercase();
        let price = s.price_ex.unwrap();
        if acct.is_empty() {
            anon_idx += 1;
            let _ = anon_idx;
            anon_kept.push(s);
            continue;
        }
        match per_account.get(&acct) {
            Some(existing) if existing.price_ex.unwrap() <= price => {}
            _ => {
                per_account.insert(acct, s);
            }
        }
    }

    let mut deduped: Vec<&ListingSample> = per_account.into_values().collect();
    deduped.extend(anon_kept);
    let dropped_dupes = n_raw.saturating_sub(deduped.len());
    if dropped_dupes > 0 {
        notes.push(format!("deduped {} duplicate/unpriced listings", dropped_dupes));
    }

    deduped.sort_by(|a, b| {
        a.price_ex
            .unwrap()
            .partial_cmp(&b.price_ex.unwrap())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    // 3. Anti-bait filter: compare against median of cheapest up to 10 listings.
    let filtered: Vec<&ListingSample> = if deduped.len() >= 3 {
        let top_k = deduped.len().min(10);
        let top_prices: Vec<f64> = deduped[..top_k]
            .iter()
            .map(|s| s.price_ex.unwrap())
            .collect();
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

    // 4. Time-decay weights.
    let mut pairs: Vec<(f64, f64)> = filtered
        .iter()
        .map(|s| {
            let price = s.price_ex.unwrap();
            let w = match s.indexed {
                Some(ts) => {
                    let age = now.signed_duration_since(ts);
                    if age < Duration::hours(24) {
                        1.0
                    } else if age < Duration::days(3) {
                        0.7
                    } else {
                        0.4
                    }
                }
                None => 0.7,
            };
            (price, w)
        })
        .collect();

    pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // 5. Weighted quantiles.
    let quick_sell_ex = weighted_quantile(&pairs, 0.15);
    let list_price_ex = weighted_quantile(&pairs, 0.30);
    let q25 = weighted_quantile(&pairs, 0.25);
    let q50 = weighted_quantile(&pairs, 0.50);
    let high_ex = weighted_quantile(&pairs, 0.75);

    // 6. Confidence level.
    let spread = if q50 > 0.0 { (high_ex - q25) / q50 } else { f64::INFINITY };
    let confidence = if n_used >= 10 && spread < 0.6 {
        Confidence::High
    } else if n_used >= 5 {
        Confidence::Medium
    } else if n_used >= 1 {
        Confidence::Low
    } else {
        Confidence::None
    };

    if n_used >= 10 && spread >= 0.6 {
        notes.push(format!("wide price spread (IQR/median = {:.2})", spread));
    }

    PriceEstimate {
        quick_sell_ex,
        list_price_ex,
        high_ex,
        n_raw,
        n_used,
        confidence,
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

/// Computes weighted quantile q in [0, 1] over price-sorted `(value, weight)` pairs.
pub fn weighted_quantile(sorted_pairs: &[(f64, f64)], q: f64) -> f64 {
    if sorted_pairs.is_empty() {
        return 0.0;
    }
    if sorted_pairs.len() == 1 {
        return sorted_pairs[0].0;
    }
    let total_w: f64 = sorted_pairs.iter().map(|(_, w)| *w).sum();
    if total_w <= 0.0 {
        return sorted_pairs[0].0;
    }
    let target = q.clamp(0.0, 1.0) * total_w;
    let mut cum = 0.0;
    for &(val, w) in sorted_pairs {
        cum += w;
        if cum >= target {
            return val;
        }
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

/// Formats an Exalted Orb value compactly for tables.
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
