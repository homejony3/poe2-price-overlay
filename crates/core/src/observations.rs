use crate::estimate::weighted_quantile;
use crate::item::Rarity;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub league: String,
    pub item_class: String,
    pub base_type: String,
    pub rarity: Rarity,
    pub ilvl: Option<u32>,
    pub stats: Vec<(String, f64)>,
    pub price_ex: f64,
    pub indexed: Option<DateTime<Utc>>,
    pub fetched_at: DateTime<Utc>,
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

/// Simple local k-NN predictor over previously fetched trade listings.
#[derive(Debug, Clone)]
pub struct KnnPredictor {
    path: PathBuf,
    observations: Vec<Observation>,
}

impl KnnPredictor {
    pub fn load(path: PathBuf) -> Self {
        let mut observations = Vec::new();
        let cutoff = Utc::now() - Duration::days(7);
        if let Ok(file) = fs::File::open(&path) {
            let reader = BufReader::new(file);
            for line in reader.lines().map_while(Result::ok) {
                if let Ok(obs) = serde_json::from_str::<Observation>(&line) {
                    if obs.fetched_at >= cutoff && obs.price_ex.is_finite() && obs.price_ex > 0.0 {
                        observations.push(obs);
                    }
                }
            }
        }
        Self { path, observations }
    }

    pub fn observation_count(&self) -> usize {
        self.observations.len()
    }

    pub fn record(&mut self, obs: Vec<Observation>) {
        if obs.is_empty() {
            return;
        }
        let _ = append_observations(&self.path, &obs);
        self.observations.extend(obs);
    }

    /// Predicts `(median_ex, neighbor_count)` if at least 8 recent observations from the same
    /// `item_class` and `league` have similarity >= 0.6.
    pub fn predict(
        &self,
        item_stats: &[(String, f64)],
        item_class: &str,
        league: &str,
    ) -> Option<(f64, usize)> {
        if item_stats.is_empty() {
            return None;
        }
        let cutoff = Utc::now() - Duration::days(7);
        let item_map: HashMap<&str, f64> = item_stats
            .iter()
            .filter(|(_, v)| v.is_finite() && *v != 0.0)
            .map(|(k, v)| (k.as_str(), *v))
            .collect();
        if item_map.is_empty() {
            return None;
        }

        let mut neighbors: Vec<(f64, f64)> = Vec::new(); // (similarity, price_ex)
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
            if sim >= 0.6 {
                neighbors.push((sim, obs.price_ex));
            }
        }

        if neighbors.len() < 8 {
            return None;
        }

        // Keep top-k = 15 by similarity descending.
        neighbors.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        neighbors.truncate(15);
        let count = neighbors.len();

        // Weighted median by similarity score.
        let mut price_weight: Vec<(f64, f64)> = neighbors
            .into_iter()
            .map(|(sim, price)| (price, sim))
            .collect();
        price_weight.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let med = weighted_quantile(&price_weight, 0.5);
        if med.is_finite() && med > 0.0 {
            Some((med, count))
        } else {
            None
        }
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
