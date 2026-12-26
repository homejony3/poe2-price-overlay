use crate::estimate::PriceEstimate;
use crate::item::{ParsedItem, Rarity};
use crate::ninja::NinjaPrices;
use crate::trade::{BuyoutKind, Listing};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

const RETENTION_DAYS: i64 = 14;
const MAX_CLEARED_SALES: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClearanceKind {
    LikelySold,
    ExpiredOrDelisted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveListingRecord {
    pub listing_id: String,
    pub query_key: String,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub price_ex: f64,
    pub buyout_kind: BuyoutKind,
    pub account: String,
    pub league: String,
    pub item_class: String,
    pub base_type: String,
    pub archetype: String,
    pub rarity: Rarity,
    pub ilvl: Option<u32>,
    pub corrupted: bool,
    pub name: Option<String>,
    pub stats: Vec<(String, f64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClearedSale {
    pub listing_id: String,
    pub detected_at: DateTime<Utc>,
    pub first_seen_at: DateTime<Utc>,
    pub price_ex: f64,
    pub buyout_kind: BuyoutKind,
    pub clearance: ClearanceKind,
    pub sale_confidence: f64,
    pub league: String,
    pub item_class: String,
    pub base_type: String,
    pub archetype: String,
    pub rarity: Rarity,
    pub ilvl: Option<u32>,
    pub corrupted: bool,
    pub name: Option<String>,
    pub stats: Vec<(String, f64)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VelocitySignal {
    pub velocity_48h_pct: Option<f64>,
    pub sample_count: usize,
    pub label: String,
}

/// Local snapshotter that detects disappeared Trade2 listings as inferred cleared sales
/// and computes 48-hour price velocity per archetype.
#[derive(Debug, Clone)]
pub struct VelocityTracker {
    active_path: PathBuf,
    sales_path: PathBuf,
    active: HashMap<String, ActiveListingRecord>,
    cleared_sales: Vec<ClearedSale>,
}

impl VelocityTracker {
    pub fn load(data_dir: &Path) -> Self {
        let active_path = data_dir.join("active_listings.json");
        let sales_path = data_dir.join("cleared_sales.jsonl");
        let cutoff = Utc::now() - Duration::days(RETENTION_DAYS);

        let active: HashMap<String, ActiveListingRecord> = fs::read_to_string(&active_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        let mut cleared_sales = Vec::new();
        if let Ok(file) = fs::File::open(&sales_path) {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                if let Ok(cs) = serde_json::from_str::<ClearedSale>(&line) {
                    if cs.detected_at >= cutoff && cs.price_ex.is_finite() && cs.price_ex > 0.0 {
                        cleared_sales.push(cs);
                    }
                }
            }
        }
        if cleared_sales.len() > MAX_CLEARED_SALES {
            let drop_n = cleared_sales.len() - MAX_CLEARED_SALES;
            cleared_sales.drain(0..drop_n);
        }

        Self {
            active_path,
            sales_path,
            active,
            cleared_sales,
        }
    }

    pub fn cleared_sales(&self) -> &[ClearedSale] {
        &self.cleared_sales
    }

    pub fn archetype_key(
        item_class: &str,
        base_type: &str,
        rarity: Rarity,
        name: Option<&str>,
        ilvl: Option<u32>,
    ) -> String {
        if rarity == Rarity::Unique {
            let u = name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(base_type)
                .trim()
                .to_ascii_lowercase();
            format!("unique::{}", u)
        } else {
            let bracket = ilvl.map(|l| (l / 10) * 10).unwrap_or(0);
            format!(
                "{}::{}::i{}",
                item_class.trim().to_ascii_lowercase(),
                rarity_tag(rarity),
                bracket
            )
        }
    }

    /// Updates active snapshot for `query_key` and infers sales for listings that vanished.
    pub fn ingest_snapshot(
        &mut self,
        league: &str,
        query_key: &str,
        item_class: &str,
        listings: &[Listing],
        now: DateTime<Utc>,
    ) -> Vec<ClearedSale> {
        let seen_ids: HashSet<&str> = listings
            .iter()
            .map(|l| l.listing_id.as_str())
            .filter(|id| !id.is_empty())
            .collect();

        // Avoid page-eviction false positives: on a full page (>=10 listings), ignore tail listings near max_seen_price.
        let max_seen_price = listings
            .iter()
            .filter_map(|l| l.adjusted_price_ex.or(l.price_ex))
            .fold(0.0_f64, f64::max);
        let tail_cutoff = if seen_ids.len() >= 10 {
            max_seen_price * 0.90
        } else {
            max_seen_price * 1.05
        };

        let vanished_ids: Vec<String> = self
            .active
            .iter()
            .filter(|(_, rec)| {
                rec.query_key == query_key
                    && !seen_ids.contains(rec.listing_id.as_str())
                    && (max_seen_price <= 0.0 || rec.price_ex <= tail_cutoff)
                    && now.signed_duration_since(rec.last_seen_at) >= Duration::minutes(1)
            })
            .map(|(id, _)| id.clone())
            .collect();

        let mut vanished_by_acct: HashMap<String, usize> = HashMap::new();
        for id in &vanished_ids {
            if let Some(rec) = self.active.get(id) {
                *vanished_by_acct
                    .entry(rec.account.to_ascii_lowercase())
                    .or_default() += 1;
            }
        }

        let mut inferred = Vec::new();
        for id in vanished_ids {
            if let Some(rec) = self.active.remove(&id) {
                let acct_count = vanished_by_acct
                    .get(&rec.account.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(1);
                let age_hours = now.signed_duration_since(rec.first_seen_at).num_hours();
                let (clearance, conf) = if acct_count >= 3
                    || (age_hours > 72 && rec.buyout_kind != BuyoutKind::InstantBuyout)
                {
                    (ClearanceKind::ExpiredOrDelisted, 0.20)
                } else if rec.buyout_kind == BuyoutKind::InstantBuyout {
                    (ClearanceKind::LikelySold, 0.85)
                } else if age_hours < 48 {
                    (ClearanceKind::LikelySold, 0.65)
                } else {
                    (ClearanceKind::ExpiredOrDelisted, 0.30)
                };

                if clearance == ClearanceKind::LikelySold {
                    inferred.push(ClearedSale {
                        listing_id: rec.listing_id,
                        detected_at: now,
                        first_seen_at: rec.first_seen_at,
                        price_ex: rec.price_ex,
                        buyout_kind: rec.buyout_kind,
                        clearance,
                        sale_confidence: conf,
                        league: rec.league,
                        item_class: rec.item_class,
                        base_type: rec.base_type,
                        archetype: rec.archetype,
                        rarity: rec.rarity,
                        ilvl: rec.ilvl,
                        corrupted: rec.corrupted,
                        name: rec.name,
                        stats: rec.stats,
                    });
                }
            }
        }

        for l in listings {
            if l.listing_id.is_empty() {
                continue;
            }
            let Some(price_ex) = l
                .adjusted_price_ex
                .or(l.price_ex)
                .filter(|p| p.is_finite() && *p > 0.0)
            else {
                continue;
            };
            let name = (!l.item_summary.name.is_empty()).then(|| l.item_summary.name.clone());
            let arch = Self::archetype_key(
                item_class,
                &l.item_summary.type_line,
                l.item_summary.rarity,
                name.as_deref(),
                l.item_summary.ilvl,
            );
            self.active
                .entry(l.listing_id.clone())
                .and_modify(|rec| {
                    rec.last_seen_at = now;
                    rec.price_ex = price_ex;
                    rec.buyout_kind = l.buyout_kind;
                })
                .or_insert_with(|| ActiveListingRecord {
                    listing_id: l.listing_id.clone(),
                    query_key: query_key.to_string(),
                    first_seen_at: now,
                    last_seen_at: now,
                    price_ex,
                    buyout_kind: l.buyout_kind,
                    account: l.account.clone(),
                    league: league.to_string(),
                    item_class: item_class.to_string(),
                    base_type: l.item_summary.type_line.clone(),
                    archetype: arch,
                    rarity: l.item_summary.rarity,
                    ilvl: l.item_summary.ilvl,
                    corrupted: l.item_summary.corrupted,
                    name,
                    stats: l.stat_values.clone(),
                });
        }

        if !inferred.is_empty() {
            self.append_sales(&inferred);
            self.cleared_sales.extend(inferred.iter().cloned());
            if self.cleared_sales.len() > MAX_CLEARED_SALES {
                let drop_n = self.cleared_sales.len() - MAX_CLEARED_SALES;
                self.cleared_sales.drain(0..drop_n);
            }
        }
        self.save_active();
        inferred
    }

    /// Computes 48h price momentum from cleared sales (or poe.ninja 7d sparkline for stackables).
    pub fn velocity_for_item(
        &self,
        item: &ParsedItem,
        league: &str,
        ninja: &NinjaPrices,
        now: DateTime<Utc>,
    ) -> VelocitySignal {
        if let Some((_, chg)) = ninja.lookup_item_exchange(item) {
            if let Some(c) = chg {
                return format_signal(Some(c), 1, "7d");
            }
            if item.is_ninja_candidate() {
                return VelocitySignal {
                    velocity_48h_pct: None,
                    sample_count: 0,
                    label: "— Stable".to_string(),
                };
            }
        } else if let Some((_, Some(c))) = ninja.lookup_stash_item(item) {
            return format_signal(Some(c), 1, "7d");
        } else if item.is_ninja_candidate() {
            return VelocitySignal {
                velocity_48h_pct: None,
                sample_count: 0,
                label: "— Stable".to_string(),
            };
        }

        let arch = Self::archetype_key(
            &item.item_class,
            &item.base_type,
            item.rarity,
            item.name.as_deref(),
            item.ilvl,
        );
        let mut recent: Vec<f64> = Vec::new();
        let mut prior: Vec<f64> = Vec::new();
        for s in &self.cleared_sales {
            if !s.league.eq_ignore_ascii_case(league) || s.archetype != arch {
                continue;
            }
            let age_h = now.signed_duration_since(s.detected_at).num_hours();
            if (0..24).contains(&age_h) {
                recent.push(s.price_ex);
            } else if (24..=72).contains(&age_h) {
                prior.push(s.price_ex);
            }
        }

        let n = recent.len() + prior.len();
        if recent.len() >= 2 && prior.len() >= 2 {
            let m_new = median(&mut recent);
            let m_old = median(&mut prior);
            if m_old > 0.0 {
                let pct = ((m_new - m_old) / m_old) * 100.0;
                return format_signal(Some(pct), n, "48h");
            }
        }
        VelocitySignal {
            velocity_48h_pct: None,
            sample_count: n,
            label: "— Stable".to_string(),
        }
    }

    fn save_active(&self) {
        if let Some(parent) = self.active_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(&self.active) {
            let _ = fs::write(&self.active_path, json);
        }
    }

    fn append_sales(&self, sales: &[ClearedSale]) {
        if let Some(parent) = self.sales_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.sales_path)
        {
            for s in sales {
                if let Ok(line) = serde_json::to_string(s) {
                    let _ = writeln!(file, "{}", line);
                }
            }
        }
    }
}

/// Adjusts Quick-Sell recommendation based on live 48h market momentum.
pub fn apply_velocity_adjustment(est: &mut PriceEstimate, vel: &VelocitySignal) {
    let Some(pct) = vel.velocity_48h_pct else {
        return;
    };
    if est.list_price_ex <= 0.0 {
        return;
    }
    if pct <= -15.0 {
        est.quick_sell_ex = (est.quick_sell_ex * 0.925).max(0.1);
        est.notes.push(format!(
            "Falling market ({:.0}% {}) — tightened quick-sell",
            pct,
            if vel.label.contains("7d") {
                "7d"
            } else {
                "48h"
            }
        ));
    } else if pct >= 15.0 {
        est.quick_sell_ex = est
            .quick_sell_ex
            .max(est.list_price_ex * 0.96)
            .min(est.list_price_ex);
        est.notes.push(format!(
            "Rising market (+{:.0}% {}) — avoid undercutting",
            pct,
            if vel.label.contains("7d") {
                "7d"
            } else {
                "48h"
            }
        ));
    }
}

fn format_signal(pct_opt: Option<f64>, sample_count: usize, window: &str) -> VelocitySignal {
    let Some(pct) = pct_opt else {
        return VelocitySignal {
            velocity_48h_pct: None,
            sample_count,
            label: "— Stable".to_string(),
        };
    };
    let label = if pct >= 5.0 {
        format!("▲ +{:.0}% ({})", pct, window)
    } else if pct <= -5.0 {
        format!("▼ {:.0}% ({})", pct, window)
    } else {
        format!("— Stable ({})", window)
    };
    VelocitySignal {
        velocity_48h_pct: Some(pct),
        sample_count,
        label,
    }
}

fn rarity_tag(r: Rarity) -> &'static str {
    match r {
        Rarity::Normal => "n",
        Rarity::Magic => "m",
        Rarity::Rare => "r",
        Rarity::Unique => "u",
        Rarity::Currency => "c",
        Rarity::Gem => "g",
        Rarity::Other => "o",
    }
}

fn median(vals: &mut [f64]) -> f64 {
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = vals.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        vals[n / 2]
    } else {
        (vals[n / 2 - 1] + vals[n / 2]) / 2.0
    }
}
