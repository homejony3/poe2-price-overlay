use crate::{parse_item_text, Rarity, StatDb};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

const MAX_BYTES: u64 = 512 * 1024;
const MAX_ITEMS: usize = 256;
const MIN_SLOT_ITEMS: usize = 8;

#[derive(Default, Debug, Clone)]
pub(crate) struct EquippedUsage {
    slots: HashMap<String, SlotUsage>,
    sampled_at: Option<DateTime<Utc>>,
}

#[derive(Default, Debug, Clone)]
struct SlotUsage {
    count: usize,
    counts: HashMap<String, usize>,
}

#[derive(Deserialize)]
struct Import {
    league: String,
    sampled_at: DateTime<Utc>,
    items: Vec<String>,
}

impl EquippedUsage {
    pub(crate) fn qualified_count(&self) -> usize {
        self.slots
            .values()
            .filter(|slot| slot.count >= MIN_SLOT_ITEMS)
            .map(|slot| slot.count)
            .sum()
    }

    pub(crate) fn load(cache_dir: &Path, league: &str, stats: &StatDb, now: DateTime<Utc>) -> Self {
        let Ok(file) = std::fs::File::open(cache_dir.join("equipped_samples.json")) else {
            return Self::default();
        };
        let mut bytes = Vec::new();
        if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
            || bytes.len() as u64 > MAX_BYTES
        {
            return Self::default();
        }
        let Ok(import) = serde_json::from_slice::<Import>(&bytes) else {
            return Self::default();
        };
        if !import.league.trim().eq_ignore_ascii_case(league.trim())
            || import.sampled_at > now
            || now - import.sampled_at > Duration::days(7)
        {
            return Self::default();
        }
        let mut usage = Self {
            sampled_at: Some(import.sampled_at),
            ..Self::default()
        };
        let mut seen = HashSet::new();
        for raw in import.items.into_iter().take(MAX_ITEMS) {
            let Ok(item) = parse_item_text(&raw) else {
                continue;
            };
            if item.rarity != Rarity::Rare || !item.rarity.is_gear() {
                continue;
            }
            let Some(slot) = crate::trade_category_for_item_class(&item.item_class) else {
                continue;
            };
            let mut affixes = item
                .mods
                .iter()
                .map(|m| (m.kind.label(), m.text.as_str()))
                .collect::<Vec<_>>();
            affixes.sort_unstable();
            let key = serde_json::to_vec(&(slot, &item.base_type, item.corrupted, affixes))
                .unwrap_or_default();
            if !seen.insert(crate::observations::fingerprint(&key)) {
                continue;
            }
            let mut ids = HashSet::new();
            for modifier in &item.mods {
                ids.extend(
                    stats
                        .match_mod_all_prefer_explicit(modifier, &item.item_class, true)
                        .into_iter()
                        .map(|(value, _, _)| value.id),
                );
            }
            if ids.is_empty() {
                continue;
            }
            let slot = usage.slots.entry(slot.to_string()).or_default();
            slot.count += 1;
            for id in ids {
                *slot.counts.entry(id).or_default() += 1;
            }
        }
        usage
    }

    pub(crate) fn bonuses(&self, item_class: &str) -> (usize, HashMap<String, f64>) {
        if self
            .sampled_at
            .is_none_or(|at| Utc::now() - at > Duration::days(7))
        {
            return (0, HashMap::new());
        }
        let Some(slot) = crate::trade_category_for_item_class(item_class)
            .and_then(|id| self.slots.get(id))
            .filter(|slot| slot.count >= MIN_SLOT_ITEMS)
        else {
            return (0, HashMap::new());
        };
        let bonuses = slot
            .counts
            .iter()
            .filter_map(|(id, count)| {
                let share = *count as f64 / slot.count as f64;
                (*count >= 3 && share >= 0.30)
                    .then(|| (id.clone(), ((share - 0.25) * 10.0).min(7.0)))
            })
            .collect();
        (slot.count, bonuses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn import_is_league_scoped_deduplicated_and_requires_slot_coverage() {
        let stats = StatDb::from_json_str(include_str!("../tests/fixtures/stats.json")).unwrap();
        let now = Utc::now();
        let path = std::env::temp_dir().join(format!(
            "poe2-equipment-test-{}-{}",
            std::process::id(),
            now.timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir(&path).unwrap();
        let file = path.join("equipped_samples.json");
        let items: Vec<_> = (100..108).map(|life| format!(
            "Item Class: Rings\nRarity: Rare\nSample\nRuby Ring\n--------\nItem Level: 80\n--------\n+{life} to maximum Life"
        )).collect();
        let write = |items: &[String], sampled_at| {
            std::fs::write(
                &file,
                json!({"league":"Current", "sampled_at":sampled_at, "items":items}).to_string(),
            )
            .unwrap();
        };
        let mut duplicate = vec![items[0].clone(); 10];
        duplicate.extend_from_slice(&items[1..7]);
        write(&duplicate, now);
        assert_eq!(
            EquippedUsage::load(&path, "Current", &stats, now).qualified_count(),
            0
        );
        write(&items, now);
        let usage = EquippedUsage::load(&path, "current", &stats, now);
        let (count, bonuses) = usage.bonuses("Rings");
        assert_eq!(count, 8);
        assert!(bonuses["explicit.stat_3299347043"] > 0.0);
        assert_eq!(usage.bonuses("Belts").0, 0);
        assert_eq!(
            EquippedUsage::load(&path, "Other", &stats, now).qualified_count(),
            0
        );
        write(&items, now - Duration::days(8));
        assert_eq!(
            EquippedUsage::load(&path, "Current", &stats, now).qualified_count(),
            0
        );
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(path).unwrap();
    }
}
