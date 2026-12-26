use crate::{Listing, ParsedItem, PriceEstimate, Rarity, SearchMode};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const VALIDATION_WINDOW_HOURS: i64 = 7 * 24;
pub const VALIDATION_MIN_MINUTES: i64 = 15;
const MAX_HISTORIES: usize = 96;
const MAX_SEEN_IDS: usize = 300;
pub const VALIDATION_MIN_SELLERS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskComparison {
    pub earlier_estimate_ex: f64,
    pub later_median_ask_ex: f64,
    pub earlier_samples: usize,
    pub later_sellers: usize,
    pub earlier_at: DateTime<Utc>,
    pub later_at: DateTime<Utc>,
    #[serde(skip)]
    pub is_new: bool,
}

impl AskComparison {
    pub fn change_pct(&self) -> f64 {
        (self.later_median_ask_ex / self.earlier_estimate_ex - 1.0) * 100.0
    }

    pub fn is_current_at(&self, now: DateTime<Utc>) -> bool {
        in_validation_window(self.later_at, now)
    }
}

fn in_validation_window(at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    at <= now && now - at <= Duration::hours(VALIDATION_WINDOW_HOURS)
}

#[derive(Debug, Serialize, Deserialize)]
struct Anchor {
    at: DateTime<Utc>,
    estimate_ex: f64,
    samples: usize,
    listing_ids: Vec<u64>,
    #[serde(default)]
    seller_ids: Vec<u64>,
    comparison: Option<AskComparison>,
}

pub(crate) struct AskValidation {
    path: Option<PathBuf>,
    histories: HashMap<u64, Anchor>,
}

impl AskValidation {
    pub(crate) fn load(path: Option<PathBuf>) -> Self {
        let histories = path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut store = Self { path, histories };
        store.prune(Utc::now());
        store
    }

    fn prune(&mut self, now: DateTime<Utc>) {
        self.histories
            .retain(|_, entry| in_validation_window(entry.at, now));
        if self.histories.len() > MAX_HISTORIES {
            let mut by_time: Vec<_> = self
                .histories
                .iter()
                .map(|(key, entry)| (*key, entry.at))
                .collect();
            by_time.sort_unstable_by_key(|(_, at)| *at);
            for (key, _) in by_time
                .into_iter()
                .take(self.histories.len() - MAX_HISTORIES)
            {
                self.histories.remove(&key);
            }
        }
    }

    pub(crate) fn get(&self, key: u64, now: DateTime<Utc>) -> Option<AskComparison> {
        let comparison = self.histories.get(&key)?.comparison.as_ref()?;
        comparison.is_current_at(now).then(|| AskComparison {
            is_new: false,
            ..comparison.clone()
        })
    }

    pub(crate) fn observe(
        &mut self,
        key: u64,
        now: DateTime<Utc>,
        rows: &[&Listing],
        fresh_ids: &HashSet<String>,
        estimate: &PriceEstimate,
    ) -> Option<AskComparison> {
        self.prune(now);
        if estimate.n_used < VALIDATION_MIN_SELLERS || !valid_price(estimate.list_price_ex) {
            return self.get(key, now);
        }
        // The displayed baseline estimate uses the entire usable pool.
        if rows.iter().any(|listing| {
            listing.price_ex.is_some_and(valid_price) && !fresh_ids.contains(&listing.listing_id)
        }) {
            return self.get(key, now);
        }
        let candidates: Vec<_> = rows
            .iter()
            .filter_map(|listing| {
                if listing.similarity_score < 0.60
                    || !listing
                        .indexed
                        .is_some_and(|at| at <= now && now - at <= Duration::days(3))
                {
                    return None;
                }
                let price = listing.price_ex.filter(|&price| valid_price(price))?;
                Some((
                    listing.listing_id.as_str(),
                    listing.account.trim().to_ascii_lowercase(),
                    price,
                ))
            })
            .collect();
        if candidates.is_empty() {
            return self.get(key, now);
        }
        let previous = self.histories.get(&key);
        if previous.is_some_and(|entry| (now - entry.at).num_minutes() < VALIDATION_MIN_MINUTES) {
            return self.get(key, now);
        }
        let mut seen: Vec<_> = previous
            .map(|entry| entry.listing_ids.clone())
            .unwrap_or_default();
        let previous_sellers = previous
            .map(|entry| entry.seller_ids.as_slice())
            .unwrap_or_default();
        let mut asks = HashMap::<u64, f64>::new();
        let mut ids = Vec::new();
        for (id, seller, price) in candidates {
            if id.is_empty() || seller.is_empty() {
                continue;
            }
            let digest = hash(id);
            let seller = hash(&seller);
            if seen.contains(&digest) || ids.contains(&digest) || previous_sellers.contains(&seller)
            {
                continue;
            }
            ids.push(digest);
            asks.entry(seller)
                .and_modify(|ask| *ask = ask.min(price))
                .or_insert(price);
        }
        if asks.len() < VALIDATION_MIN_SELLERS {
            return self.get(key, now);
        }
        let seller_ids = rows
            .iter()
            .filter_map(|listing| {
                let seller = listing.account.trim().to_ascii_lowercase();
                (!seller.is_empty()).then(|| hash(&seller))
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let mut prices: Vec<_> = asks.into_values().collect();
        prices.sort_unstable_by(f64::total_cmp);
        let median = (prices[(prices.len() - 1) / 2] + prices[prices.len() / 2]) * 0.5;
        let comparison = previous.map(|entry| AskComparison {
            earlier_estimate_ex: entry.estimate_ex,
            later_median_ask_ex: median,
            earlier_samples: entry.samples,
            later_sellers: prices.len(),
            earlier_at: entry.at,
            later_at: now,
            is_new: true,
        });
        for listing in rows {
            if !listing.listing_id.is_empty() {
                let id = hash(&listing.listing_id);
                if !seen.contains(&id) {
                    seen.push(id);
                }
            }
        }
        if seen.len() > MAX_SEEN_IDS {
            seen.drain(..seen.len() - MAX_SEEN_IDS);
        }
        self.histories.insert(
            key,
            Anchor {
                at: now,
                estimate_ex: estimate.list_price_ex,
                samples: estimate.n_used,
                listing_ids: seen,
                seller_ids,
                comparison: comparison.clone(),
            },
        );
        self.prune(now);
        self.save();
        comparison
    }

    fn save(&self) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        if let Some(dir) = path.parent() {
            if std::fs::create_dir_all(dir).is_err() {
                return;
            }
        }
        let Ok(payload) = serde_json::to_vec(&self.histories) else {
            return;
        };
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, payload).is_ok() {
            let _ = std::fs::rename(tmp, path);
        }
    }
}

fn valid_price(price: f64) -> bool {
    price.is_finite() && price > 0.0
}

fn hash(text: &str) -> u64 {
    // Keep on-disk fingerprints stable across restarts and Rust upgrades.
    text.bytes().fold(0xcbf29ce484222325, |digest, byte| {
        (digest ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

pub(crate) fn history_key(league: &str, item: &ParsedItem, mode: SearchMode, query: &Value) -> u64 {
    let mut item = item.clone();
    item.raw_text.clear();
    if item.rarity != Rarity::Unique {
        item.name = None;
    }
    item.mods
        .sort_by_cached_key(|modifier| serde_json::to_string(modifier).unwrap_or_default());
    let mut query = query.clone();
    if let Some(stats) = query
        .pointer_mut("/query/stats")
        .and_then(Value::as_array_mut)
    {
        for group in stats.iter_mut() {
            if let Some(filters) = group.get_mut("filters").and_then(Value::as_array_mut) {
                filters.sort_by_cached_key(Value::to_string);
            }
        }
        stats.sort_by_cached_key(Value::to_string);
    }
    hash(&serde_json::to_string(&(league, item, mode.label(), query)).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_item_text, parse_listing_json, NinjaPrices};
    use serde_json::json;

    fn listings(prefix: &str, prices: &[u32]) -> Vec<Listing> {
        prices
            .iter()
            .enumerate()
            .map(|(i, price)| {
                parse_listing_json(
                    &json!({
                        "id": format!("{prefix}-private-listing-{i}"),
                        "listing": {
                        "account": { "name": format!("{prefix}-private-seller-{i}") },
                        "indexed": Utc::now() - Duration::hours(2),
                            "price": { "amount": price, "currency": "exalted" },
                        },
                        "item": {}
                    }),
                    &NinjaPrices::default(),
                )
                .unwrap()
            })
            .collect()
    }

    fn fresh(listings: &[Listing]) -> HashSet<String> {
        listings.iter().map(|l| l.listing_id.clone()).collect()
    }

    #[test]
    fn new_listing_ids_from_previous_sellers_do_not_count_as_new_sellers() {
        let now = Utc::now();
        let mut history = AskValidation::load(None);
        let original = listings("original", &[19, 20, 21]);
        let mut later = listings("later", &[1, 24, 26]);
        later[0].account = original[0].account.to_uppercase();
        let mut estimate = PriceEstimate::from_single(20.0, "test");
        estimate.n_used = 3;
        let original_rows: Vec<_> = original.iter().collect();
        assert!(history
            .observe(
                8,
                now - Duration::minutes(30),
                &original_rows,
                &fresh(&original),
                &estimate
            )
            .is_none());
        let later_rows: Vec<_> = later.iter().collect();
        assert_ne!(original[0].listing_id, later[0].listing_id);
        assert!(history
            .observe(8, now, &later_rows, &fresh(&later), &estimate)
            .is_none());
        later.extend(listings("another seller", &[28]));
        let later_rows: Vec<_> = later.iter().collect();
        let comparison = history
            .observe(8, now, &later_rows, &fresh(&later), &estimate)
            .unwrap();
        assert_eq!(comparison.later_sellers, 3);
        assert_eq!(comparison.later_median_ask_ex, 26.0);
    }

    #[test]
    fn history_validates_fresh_distinct_asks_and_persists_without_listing_or_account_text() {
        let now = Utc::now();
        let then = now - Duration::minutes(30);
        let dir = std::env::temp_dir().join(format!(
            "poe2-asking-history-{}-{}",
            std::process::id(),
            now.timestamp_nanos_opt().unwrap()
        ));
        let path = dir.join("asks.json");
        let mut history = AskValidation::load(Some(path.clone()));
        let original = listings("original", &[19, 20, 21]);
        let later = listings("later", &[22, 24, 28]);
        let original_rows: Vec<_> = original.iter().collect();
        let later_rows: Vec<_> = later.iter().collect();
        let mut estimate = PriceEstimate::from_single(20.0, "test");
        estimate.n_used = 3;
        assert!(history
            .observe(8, then, &original_rows, &fresh(&original), &estimate)
            .is_none());
        assert!(history
            .observe(
                8,
                then + Duration::minutes(5),
                &later_rows,
                &fresh(&later),
                &estimate
            )
            .is_none());
        assert!(history
            .observe(8, now, &later_rows, &HashSet::new(), &estimate)
            .is_none());
        assert!(history
            .observe(8, now, &original_rows, &fresh(&original), &estimate)
            .is_none());
        let comparison = history
            .observe(8, now, &later_rows, &fresh(&later), &estimate)
            .unwrap();
        assert!(comparison.is_new);
        assert_eq!(comparison.earlier_samples, 3);
        assert_eq!(comparison.later_sellers, 3);
        assert_eq!(comparison.later_median_ask_ex, 24.0);
        assert!((comparison.change_pct() - 20.0).abs() < 1e-6);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("private-listing") && !raw.contains("private-seller"));
        let restored = AskValidation::load(Some(path.clone()));
        assert_eq!(restored.get(8, now).unwrap().later_median_ask_ex, 24.0);
        assert!(!restored.get(8, now).unwrap().is_new);
        let cached = history
            .observe(8, now, &later_rows, &HashSet::new(), &estimate)
            .unwrap();
        assert!(!cached.is_new);
        assert_eq!(cached.later_at, comparison.later_at);
        assert!(restored.get(9, now).is_none());
        assert!(restored.get(8, now + Duration::days(7)).is_some());
        assert!(restored
            .get(8, now + Duration::days(7) + Duration::milliseconds(1))
            .is_none());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn history_identity_is_league_item_and_filter_specific() {
        let item = parse_item_text(
            "Item Class: Belts\nRarity: Rare\nTest\nUtility Belt\n--------\nItem Level: 80\n--------\n+145 to maximum Life\n+96 to maximum Mana"
        ).unwrap();
        let query = json!({"query":{"stats":[{"type":"and","filters":[
            {"id":"life","value":{"min":130}}, {"id":"mana","value":{"min":80}}
        ]}]}});
        let key = |league: &str, item: &ParsedItem, query: &Value| {
            history_key(league, item, SearchMode::Standard, query)
        };
        let original = key("A", &item, &query);
        let mut equivalent = item.clone();
        equivalent.mods.reverse();
        equivalent.raw_text = "Different clipboard representation".into();
        equivalent.name = Some("Another rare name".into());
        let mut reordered = query.clone();
        reordered["query"]["stats"][0]["filters"]
            .as_array_mut()
            .unwrap()
            .reverse();
        assert_eq!(key("A", &equivalent, &reordered), original);
        assert_ne!(key("B", &item, &query), original);
        reordered["query"]["stats"][0]["filters"][0]["value"]["min"] = json!(90);
        assert_ne!(key("A", &item, &reordered), original);
        equivalent.mods[0].text = "+98 to maximum Mana".into();
        assert_ne!(key("A", &equivalent, &query), original);
    }
}
