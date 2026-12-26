use crate::item::{ItemMod, ModKind, ParsedItem};
use chrono::{DateTime, Duration, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const DEFAULT_USER_AGENT: &str = concat!(
    "poe2-price-overlay/",
    env!("CARGO_PKG_VERSION"),
    " (contact: https://github.com/homejony3/poe2-price-overlay)"
);
const STATS_URL: &str = "https://www.pathofexile.com/api/trade2/data/stats";
const ITEMS_URL: &str = "https://www.pathofexile.com/api/trade2/data/items";
const STATIC_URL: &str = "https://www.pathofexile.com/api/trade2/data/static";

#[derive(Debug, Error)]
pub enum StatsError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Deserialize)]
struct ApiResponse<T> {
    result: Vec<T>,
}

#[derive(Debug, Clone, Deserialize)]
struct StatGroup {
    #[allow(dead_code)]
    id: Option<String>,
    #[allow(dead_code)]
    label: Option<String>,
    entries: Vec<RawStatEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawStatEntry {
    id: String,
    text: String,
    #[serde(rename = "type")]
    stat_type: String,
    #[serde(default)]
    option: Option<RawOptionBlock>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawOptionBlock {
    #[serde(default)]
    options: Vec<RawOptionItem>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawOptionItem {
    id: serde_json::Value,
    text: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ItemGroup {
    #[serde(default)]
    entries: Vec<RawItemEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawItemEntry {
    #[serde(rename = "type")]
    base_type: Option<String>,
    #[allow(dead_code)]
    name: Option<String>,
}

#[derive(Debug, Clone)]
struct StatTemplateEntry {
    id: String,
    text: String,
    is_local: bool,
}

#[derive(Debug, Clone)]
struct OptionStatEntry {
    id: String,
    text: String,
    prefix: String,
    suffix: String,
    is_local: bool,
    options: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatMatch {
    pub id: String,
    pub text: String,
    pub values: Vec<f64>,
    pub option: Option<serde_json::Value>,
    #[serde(default)]
    pub inverted: bool,
    #[serde(default)]
    pub alt_ids: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PseudoIds {
    pub fire_res: Option<String>,
    pub cold_res: Option<String>,
    pub lightning_res: Option<String>,
    pub chaos_res: Option<String>,
    pub total_ele_res: Option<String>,
    pub total_res: Option<String>,
    pub life: Option<String>,
    pub mana: Option<String>,
    pub strength: Option<String>,
    pub dexterity: Option<String>,
    pub intelligence: Option<String>,
    pub all_attributes: Option<String>,
    pub total_attributes: Option<String>,
    pub empty_prefix: Option<String>,
    pub empty_suffix: Option<String>,
    pub uses_remaining: Option<String>,
}

pub(crate) struct ItemPseudos {
    pub totals: HashMap<String, f64>,
    pub flat_life: f64,
    pub flat_mana: f64,
}

/// Zero-regex O(1) template index for PoE2 Trade2 stat definitions.
/// Uses ~2-4 MB of RAM instead of ~650 MB of compiled regex DFAs.
#[derive(Debug, Clone)]
pub struct StatDb {
    by_type_template: HashMap<String, HashMap<String, Vec<StatTemplateEntry>>>,
    by_type_singular: HashMap<String, HashMap<String, Vec<StatTemplateEntry>>>,
    options_by_type: HashMap<String, Vec<OptionStatEntry>>,
    pub pseudo: PseudoIds,
    pub base_types: Vec<String>,
    pub static_images: HashMap<String, String>,
    pub total_stats: usize,
    pub last_loaded: Option<DateTime<Utc>>,
}

type MatchedStatLine = (StatMatch, String, Vec<(f64, f64)>);

impl StatDb {
    /// Parses the official `/api/trade2/data/stats` JSON payload into a lightweight O(1) lookup index.
    pub fn from_json_str(stats_json: &str) -> Result<Self, StatsError> {
        let parsed: ApiResponse<StatGroup> = serde_json::from_str(stats_json)?;
        let mut by_type_template: HashMap<String, HashMap<String, Vec<StatTemplateEntry>>> =
            HashMap::new();
        let mut by_type_singular: HashMap<String, HashMap<String, Vec<StatTemplateEntry>>> =
            HashMap::new();
        let mut options_by_type: HashMap<String, Vec<OptionStatEntry>> = HashMap::new();
        let mut pseudo = PseudoIds::default();
        let mut total_stats = 0usize;

        for group in parsed.result {
            for entry in group.entries {
                total_stats += 1;

                if entry.stat_type == "pseudo" {
                    let t = entry.text.to_ascii_lowercase();
                    if t.contains("total to fire resistance") {
                        pseudo.fire_res = Some(entry.id.clone());
                    } else if t.contains("total to cold resistance") {
                        pseudo.cold_res = Some(entry.id.clone());
                    } else if t.contains("total to lightning resistance") {
                        pseudo.lightning_res = Some(entry.id.clone());
                    } else if t.contains("total to chaos resistance") {
                        pseudo.chaos_res = Some(entry.id.clone());
                    } else if t == "+#% total elemental resistance" {
                        pseudo.total_ele_res = Some(entry.id.clone());
                    } else if t == "+#% total resistance" {
                        pseudo.total_res = Some(entry.id.clone());
                    } else if t.contains("total maximum life") {
                        pseudo.life = Some(entry.id.clone());
                    } else if t.contains("total maximum mana") {
                        pseudo.mana = Some(entry.id.clone());
                    } else if t.contains("total to strength") {
                        pseudo.strength = Some(entry.id.clone());
                    } else if t.contains("total to dexterity") {
                        pseudo.dexterity = Some(entry.id.clone());
                    } else if t.contains("total to intelligence") {
                        pseudo.intelligence = Some(entry.id.clone());
                    } else if t.contains("total to all attributes") {
                        pseudo.all_attributes = Some(entry.id.clone());
                    } else if t == "+# total to attributes" {
                        pseudo.total_attributes = Some(entry.id.clone());
                    } else if entry.id == "pseudo.pseudo_number_of_empty_prefix_mods" {
                        pseudo.empty_prefix = Some(entry.id.clone());
                    } else if entry.id == "pseudo.pseudo_number_of_empty_suffix_mods" {
                        pseudo.empty_suffix = Some(entry.id.clone());
                    } else if entry.id == "pseudo.pseudo_number_of_uses_remaining" {
                        pseudo.uses_remaining = Some(entry.id.clone());
                    }
                }

                let is_option = entry
                    .option
                    .as_ref()
                    .map(|o| !o.options.is_empty())
                    .unwrap_or(false);

                let (clean_pattern, is_local) = strip_local_marker(&entry.text);
                let stat_type = entry.stat_type.to_ascii_lowercase();

                if is_option {
                    if let Some((prefix, suffix)) = clean_pattern.split_once('#') {
                        let mut options = HashMap::new();
                        if let Some(opt) = entry.option {
                            for oi in opt.options {
                                options.insert(oi.text.trim().to_ascii_lowercase(), oi.id);
                            }
                        }
                        options_by_type
                            .entry(stat_type)
                            .or_default()
                            .push(OptionStatEntry {
                                id: entry.id,
                                text: entry.text,
                                prefix: prefix.replace("+#", "#"),
                                suffix: suffix.to_string(),
                                is_local,
                                options,
                            });
                    }
                } else {
                    let norm_key = normalize_template_key(&clean_pattern);
                    let sing_key = singularize_template(&norm_key);
                    let tpl_entry = StatTemplateEntry {
                        id: entry.id,
                        text: entry.text,
                        is_local,
                    };
                    by_type_template
                        .entry(stat_type.clone())
                        .or_default()
                        .entry(norm_key)
                        .or_default()
                        .push(tpl_entry.clone());
                    by_type_singular
                        .entry(stat_type)
                        .or_default()
                        .entry(sing_key)
                        .or_default()
                        .push(tpl_entry);
                }
            }
        }

        Ok(Self {
            by_type_template,
            by_type_singular,
            options_by_type,
            pseudo,
            base_types: Vec::new(),
            static_images: HashMap::new(),
            total_stats,
            last_loaded: Some(Utc::now()),
        })
    }

    pub fn load_static_images_from_json(&mut self, static_json: &str) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(static_json) {
            if let Some(groups) = val.get("result").and_then(|v| v.as_array()) {
                for group in groups {
                    if let Some(entries) = group.get("entries").and_then(|v| v.as_array()) {
                        for entry in entries {
                            let Some(img) = entry
                                .get("image")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                            else {
                                continue;
                            };
                            let full_url = if img.starts_with("http") {
                                img.to_string()
                            } else {
                                format!("https://web.poecdn.com{}", img)
                            };
                            if let Some(text) = entry.get("text").and_then(|v| v.as_str()) {
                                self.static_images
                                    .entry(text.trim().to_ascii_lowercase())
                                    .or_insert_with(|| full_url.clone());
                            }
                            if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                                self.static_images
                                    .entry(id.trim().to_ascii_lowercase())
                                    .or_insert_with(|| full_url.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn lookup_static_image(&self, key: &str) -> Option<&str> {
        let low = key.trim().to_ascii_lowercase();
        self.static_images.get(&low).map(|s| s.as_str())
    }

    pub fn load_base_types_from_items_json(&mut self, items_json: &str) {
        if let Ok(parsed) = serde_json::from_str::<ApiResponse<ItemGroup>>(items_json) {
            let mut bases = Vec::new();
            for group in parsed.result {
                for entry in group.entries {
                    if let Some(bt) = entry.base_type {
                        if !bt.is_empty() {
                            bases.push(bt);
                        }
                    }
                }
            }
            bases.sort();
            bases.dedup();
            self.base_types = bases;
        }
    }

    /// Loads `stats.json` (and optional `items.json`) from cache; refreshes from GGG if missing or older than 24h.
    pub async fn load_or_refresh(
        client: &reqwest::Client,
        cache_dir: &Path,
        force_refresh: bool,
    ) -> Result<Self, StatsError> {
        fs::create_dir_all(cache_dir)?;
        let stats_path = cache_dir.join("stats.json");
        let items_path = cache_dir.join("items.json");
        let static_path = cache_dir.join("static.json");

        let need_stats = force_refresh || is_stale(&stats_path, Duration::hours(24));
        let stats_json = if need_stats {
            match fetch_text(client, STATS_URL).await {
                Ok(body) => {
                    let _ = fs::write(&stats_path, &body);
                    body
                }
                Err(_) if stats_path.exists() => fs::read_to_string(&stats_path)?,
                Err(e) => return Err(e),
            }
        } else {
            fs::read_to_string(&stats_path)?
        };

        let mut db = Self::from_json_str(&stats_json)?;

        if force_refresh || is_stale(&items_path, Duration::hours(24)) {
            if let Ok(body) = fetch_text(client, ITEMS_URL).await {
                let _ = fs::write(&items_path, &body);
                db.load_base_types_from_items_json(&body);
            } else if let Ok(cached) = fs::read_to_string(&items_path) {
                db.load_base_types_from_items_json(&cached);
            }
        } else if let Ok(cached) = fs::read_to_string(&items_path) {
            db.load_base_types_from_items_json(&cached);
        }

        if force_refresh || is_stale(&static_path, Duration::hours(24)) {
            if let Ok(body) = fetch_text(client, STATIC_URL).await {
                let _ = fs::write(&static_path, &body);
                db.load_static_images_from_json(&body);
            } else if let Ok(cached) = fs::read_to_string(&static_path) {
                db.load_static_images_from_json(&cached);
            }
        } else if let Ok(cached) = fs::read_to_string(&static_path) {
            db.load_static_images_from_json(&cached);
        }

        Ok(db)
    }

    /// Protected variant routing static fetches through `TradeClient::fetch_static_json`
    /// with 429 lockout checks, `POESESSID`, and 600ms spacing between requests.
    pub async fn load_or_refresh_with_trade(
        trade: &crate::trade::TradeClient,
        cache_dir: &Path,
        force_refresh: bool,
    ) -> Result<Self, StatsError> {
        fs::create_dir_all(cache_dir)?;
        let stats_path = cache_dir.join("stats.json");
        let items_path = cache_dir.join("items.json");
        let static_path = cache_dir.join("static.json");

        let mut hit_429 = false;
        let mut fetched_any = false;

        let stats_json = if force_refresh || is_stale(&stats_path, Duration::hours(24)) {
            fetched_any = true;
            match trade.fetch_static_json(STATS_URL).await {
                Ok(body) => {
                    let _ = fs::write(&stats_path, &body);
                    body
                }
                Err(crate::trade::TradeError::RateLimited(_)) => {
                    hit_429 = true;
                    if stats_path.exists() {
                        fs::read_to_string(&stats_path)?
                    } else {
                        return Err(StatsError::Io(std::io::Error::other(
                            "Rate limited by Trade API before stats.json was cached",
                        )));
                    }
                }
                Err(_) if stats_path.exists() => fs::read_to_string(&stats_path)?,
                Err(e) => {
                    return Err(StatsError::Io(std::io::Error::other(e.to_string())));
                }
            }
        } else {
            fs::read_to_string(&stats_path)?
        };

        let mut db = Self::from_json_str(&stats_json)?;

        if !hit_429 && (force_refresh || is_stale(&items_path, Duration::hours(24))) {
            if fetched_any {
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            }
            fetched_any = true;
            match trade.fetch_static_json(ITEMS_URL).await {
                Ok(body) => {
                    let _ = fs::write(&items_path, &body);
                    db.load_base_types_from_items_json(&body);
                }
                Err(crate::trade::TradeError::RateLimited(_)) => {
                    hit_429 = true;
                    if let Ok(cached) = fs::read_to_string(&items_path) {
                        db.load_base_types_from_items_json(&cached);
                    }
                }
                Err(_) => {
                    if let Ok(cached) = fs::read_to_string(&items_path) {
                        db.load_base_types_from_items_json(&cached);
                    }
                }
            }
        } else if let Ok(cached) = fs::read_to_string(&items_path) {
            db.load_base_types_from_items_json(&cached);
        }

        if !hit_429 && (force_refresh || is_stale(&static_path, Duration::hours(24))) {
            if fetched_any {
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            }
            match trade.fetch_static_json(STATIC_URL).await {
                Ok(body) => {
                    let _ = fs::write(&static_path, &body);
                    db.load_static_images_from_json(&body);
                }
                Err(_) => {
                    if let Ok(cached) = fs::read_to_string(&static_path) {
                        db.load_static_images_from_json(&cached);
                    }
                }
            }
        } else if let Ok(cached) = fs::read_to_string(&static_path) {
            db.load_static_images_from_json(&cached);
        }

        Ok(db)
    }

    /// Matches a parsed item modifier against the official stat database in O(1).
    pub fn match_mod(&self, m: &ItemMod, item_class: &str) -> Option<StatMatch> {
        self.match_mod_prefer_explicit(m, item_class, m.kind == ModKind::Crafted)
    }

    /// Matches a modifier, optionally checking `explicit` before `crafted`/`fractured`/`desecrated`.
    /// Falls back to matching each line individually for multi-line hybrid affixes (e.g. Conqueror's
    /// `% increased Physical Damage` + `+# to Accuracy Rating`).
    pub fn match_mod_all_prefer_explicit(
        &self,
        m: &ItemMod,
        item_class: &str,
        prefer_explicit: bool,
    ) -> Vec<MatchedStatLine> {
        if let Some(sm) = self.match_mod_prefer_explicit(m, item_class, prefer_explicit) {
            return vec![(sm, m.text.replace('\n', " / "), m.ranges.clone())];
        }
        if !m.text.contains('\n') {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut range_cursor = 0usize;
        for raw_line in m.text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let (_tpl, line_vals) = extract_template_and_values(line);
            let take_n = line_vals
                .len()
                .min(m.ranges.len().saturating_sub(range_cursor));
            let line_ranges = m.ranges[range_cursor..range_cursor + take_n].to_vec();
            range_cursor += take_n;
            let sub = ItemMod {
                text: line.to_string(),
                values: line_vals,
                kind: m.kind,
                affix: m.affix,
                tier: m.tier,
                mod_name: m.mod_name.clone(),
                ranges: line_ranges.clone(),
            };
            if let Some(sm) = self.match_mod_prefer_explicit(&sub, item_class, prefer_explicit) {
                out.push((sm, line.to_string(), line_ranges));
            }
        }
        out
    }

    pub fn match_mod_prefer_explicit(
        &self,
        m: &ItemMod,
        item_class: &str,
        prefer_explicit: bool,
    ) -> Option<StatMatch> {
        let prefer_local = prefer_local_for_stat(item_class, &m.text);
        let primary = m.kind.stat_type_prefix();
        let low_cls = item_class.to_ascii_lowercase();
        let mut categories = if prefer_explicit
            && matches!(
                m.kind,
                ModKind::Crafted | ModKind::Fractured | ModKind::Desecrated
            ) {
            vec!["explicit", primary]
        } else {
            let mut c = vec![primary];
            if primary != "explicit" {
                c.push("explicit");
            }
            c
        };
        if low_cls.contains("relic") && !categories.contains(&"sanctum") {
            categories.insert(0, "sanctum");
        }
        if m.text
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("grants skill:")
            && !categories.contains(&"skill")
        {
            categories.push("skill");
        }
        if m.kind == ModKind::Unique {
            categories.push("implicit");
        }

        for cat in &categories {
            if let Some(hit) = self.match_text_in_category(&m.text, cat, prefer_local, false, None)
            {
                return Some(hit);
            }
        }

        if let Some(swapped) = swap_polarity(&m.text) {
            for cat in &categories {
                if let Some(hit) =
                    self.match_text_in_category(&swapped, cat, prefer_local, true, None)
                {
                    return Some(hit);
                }
            }
        }

        if m.text.contains('\n') {
            let space_joined = m.text.replace('\n', " ");
            for cat in &categories {
                if let Some(hit) =
                    self.match_text_in_category(&space_joined, cat, prefer_local, false, None)
                {
                    return Some(hit);
                }
            }
        }

        None
    }

    /// Validates a numeric display line against the ID supplied by Trade2. The
    /// ID disambiguates equivalent templates (including Local/Global variants).
    pub(crate) fn listing_mod_value(&self, id: &str, line: &str) -> Option<f64> {
        let (prefix, _) = id.split_once('.')?;
        let category = if prefix == "rune" { "augment" } else { prefix };
        let value_for_text = |text| {
            let matched = self
                .match_text_in_category(text, category, false, false, Some(id))
                .or_else(|| {
                    let swapped = swap_polarity(text)?;
                    self.match_text_in_category(&swapped, category, false, true, Some(id))
                })?;
            (!matched.values.is_empty()).then(|| crate::query::primary_value(&matched.values))
        };
        value_for_text(line).or_else(|| {
            if !line.contains('\n') {
                return None;
            }
            let mut values = line.lines().filter_map(value_for_text);
            let value = values.next()?;
            values.next().is_none().then_some(value)
        })
    }

    /// Resolves an unkeyed numeric line only when every entry in its group
    /// and template bucket identifies the same trade stat.
    pub(crate) fn unambiguous_listing_stat<'a>(
        &'a self,
        group: &str,
        line: &str,
    ) -> Option<(&'a str, f64)> {
        let category = if group == "rune" { "augment" } else { group };
        let (template, values) = extract_template_and_values(line.trim());
        let (first, rest) = self.template_bucket(category, &template)?.split_first()?;
        if values.is_empty() || rest.iter().any(|entry| entry.id != first.id) {
            return None;
        }
        let value = crate::query::primary_value(&values);
        value.is_finite().then_some((&first.id, value))
    }

    fn template_bucket(&self, category: &str, template: &str) -> Option<&[StatTemplateEntry]> {
        self.by_type_template
            .get(category)
            .and_then(|m| m.get(template))
            .or_else(|| {
                let sing = singularize_template(template);
                self.by_type_singular
                    .get(category)
                    .and_then(|m| m.get(&sing))
            })
            .map(Vec::as_slice)
    }

    fn match_text_in_category(
        &self,
        text: &str,
        category: &str,
        prefer_local: bool,
        negate_values: bool,
        expected_id: Option<&str>,
    ) -> Option<StatMatch> {
        let normalized = text.trim();
        let (template, mut values) = extract_template_and_values(normalized);
        if negate_values {
            for v in &mut values {
                *v = -*v;
            }
        }

        // O(1) exact template lookup, then case-insensitive singular fallback (e.g. "Charm Slots" -> "Charm Slot").
        let bucket = self.template_bucket(category, &template);
        if let Some(bucket) = bucket {
            if let Some(best) = select_template(bucket, prefer_local, expected_id) {
                let alt_ids = collect_alt_ids(bucket, best);
                return Some(StatMatch {
                    id: best.id.clone(),
                    text: best.text.clone(),
                    values,
                    option: None,
                    inverted: negate_values,
                    alt_ids,
                });
            }
        }

        // Combinatorial `#` subset lookup for mods with literal constants alongside rolls
        // (e.g. "Gain 1 Rage on Melee Hit", "Every 4 seconds, gain #..."), capped at <= 4 numbers.
        if let Some(hit) = self.match_combinatorial_in_category(
            normalized,
            category,
            prefer_local,
            negate_values,
            expected_id,
        ) {
            return Some(hit);
        }

        // Fallback: option-based stats (prefix + option text + suffix).
        if let Some(opts) = self.options_by_type.get(category) {
            let mut candidates: Vec<&OptionStatEntry> = Vec::new();
            let mut matched_opt: Option<serde_json::Value> = None;
            for opt in opts {
                if expected_id.is_some_and(|id| id != opt.id) {
                    continue;
                }
                if let Some(rest) = normalized
                    .strip_prefix(&opt.prefix)
                    .and_then(|s| s.strip_suffix(&opt.suffix))
                {
                    let key = rest.trim().to_ascii_lowercase();
                    if let Some(opt_id) = opt.options.get(&key) {
                        candidates.push(opt);
                        if matched_opt.is_none() {
                            matched_opt = Some(opt_id.clone());
                        }
                    }
                }
            }
            if !candidates.is_empty() {
                let best = candidates
                    .into_iter()
                    .min_by_key(|e| {
                        let local_rank = if e.is_local == prefer_local { 0 } else { 1 };
                        (local_rank, e.text.len())
                    })
                    .unwrap();
                let key = normalized
                    .strip_prefix(&best.prefix)
                    .and_then(|s| s.strip_suffix(&best.suffix))
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                let opt_val = best.options.get(&key).cloned().or(matched_opt);
                return Some(StatMatch {
                    id: best.id.clone(),
                    text: best.text.clone(),
                    values: Vec::new(),
                    option: opt_val,
                    inverted: negate_values,
                    alt_ids: Vec::new(),
                });
            }
        }

        None
    }

    fn match_combinatorial_in_category(
        &self,
        normalized: &str,
        category: &str,
        prefer_local: bool,
        negate_values: bool,
        expected_id: Option<&str>,
    ) -> Option<StatMatch> {
        let spans = extract_numeric_spans(normalized);
        if !(2..=4).contains(&spans.len()) {
            return None;
        }
        let n = spans.len();
        let total_masks = (1usize << n) - 1;
        // Prefer keeping fewer literals (more `#` wildcards), skipping mask 0 (already tried) and all-literal if not matched.
        for literals_keep in 1..n {
            for mask in 1..total_masks {
                if mask.count_ones() as usize != literals_keep {
                    continue;
                }
                let mut tpl = String::with_capacity(normalized.len());
                let mut vals = Vec::with_capacity(n - literals_keep);
                let mut cursor = 0usize;
                for (bit, &(s, e, v)) in spans.iter().enumerate() {
                    tpl.push_str(&normalized[cursor..s]);
                    if (mask & (1usize << bit)) != 0 {
                        tpl.push_str(&normalized[s..e]);
                    } else {
                        tpl.push('#');
                        vals.push(if negate_values { -v } else { v });
                    }
                    cursor = e;
                }
                tpl.push_str(&normalized[cursor..]);
                let bucket = self
                    .by_type_template
                    .get(category)
                    .and_then(|m| m.get(&tpl))
                    .or_else(|| {
                        let sing = singularize_template(&tpl);
                        self.by_type_singular
                            .get(category)
                            .and_then(|m| m.get(&sing))
                    });
                if let Some(bucket) = bucket {
                    if let Some(best) = select_template(bucket, prefer_local, expected_id) {
                        let alt_ids = collect_alt_ids(bucket, best);
                        return Some(StatMatch {
                            id: best.id.clone(),
                            text: best.text.clone(),
                            values: vals,
                            option: None,
                            inverted: negate_values,
                            alt_ids,
                        });
                    }
                }
            }
        }
        None
    }

    /// Computes pseudo-stat totals for resistances, life, mana, and attributes.
    pub fn pseudo_totals(&self, item: &ParsedItem) -> HashMap<String, f64> {
        self.item_pseudos(item.mods.iter().map(|m| m.text.as_str()))
            .totals
    }

    pub(crate) fn item_pseudos<'a>(&self, mods: impl IntoIterator<Item = &'a str>) -> ItemPseudos {
        let mut totals: HashMap<String, f64> = HashMap::new();
        let mut fire = 0.0;
        let mut cold = 0.0;
        let mut light = 0.0;
        let mut chaos = 0.0;
        let mut all_ele = 0.0;
        let mut life = 0.0;
        let mut mana = 0.0;
        let mut str_v = 0.0;
        let mut dex_v = 0.0;
        let mut int_v = 0.0;
        let mut all_attr = 0.0;

        for text in mods {
            for line in text.lines() {
                let low = line.trim().to_ascii_lowercase();
                if is_non_player_stat_line(&low) {
                    continue;
                }
                let Some(val) = extract_first_number(&low) else {
                    continue;
                };

                if low.contains("to all resistances") {
                    all_ele += val;
                    chaos += val;
                } else if low.contains("to all elemental resistances") {
                    all_ele += val;
                } else if low.contains("to fire and cold resistances") {
                    fire += val;
                    cold += val;
                } else if low.contains("to fire and lightning resistances") {
                    fire += val;
                    light += val;
                } else if low.contains("to cold and lightning resistances") {
                    cold += val;
                    light += val;
                } else if low.contains("to fire and chaos resistances") {
                    fire += val;
                    chaos += val;
                } else if low.contains("to cold and chaos resistances") {
                    cold += val;
                    chaos += val;
                } else if low.contains("to lightning and chaos resistances") {
                    light += val;
                    chaos += val;
                } else if low.contains("to fire resistance") && !low.contains("maximum fire") {
                    fire += val;
                } else if low.contains("to cold resistance") && !low.contains("maximum cold") {
                    cold += val;
                } else if low.contains("to lightning resistance")
                    && !low.contains("maximum lightning")
                {
                    light += val;
                } else if low.contains("to chaos resistance") && !low.contains("maximum chaos") {
                    chaos += val;
                } else if low.contains("to maximum life") && !low.contains('%') {
                    life += val;
                } else if low.contains("to maximum mana") && !low.contains('%') {
                    mana += val;
                } else if low.contains("to all attributes") {
                    all_attr += val;
                } else if low.contains("to strength and dexterity") {
                    str_v += val;
                    dex_v += val;
                } else if low.contains("to strength and intelligence") {
                    str_v += val;
                    int_v += val;
                } else if low.contains("to dexterity and intelligence") {
                    dex_v += val;
                    int_v += val;
                } else if low.contains("to strength") && !low.contains("requirements") {
                    str_v += val;
                } else if low.contains("to dexterity") && !low.contains("requirements") {
                    dex_v += val;
                } else if low.contains("to intelligence") && !low.contains("requirements") {
                    int_v += val;
                }
            }
        }

        let tot_fire = fire + all_ele;
        let tot_cold = cold + all_ele;
        let tot_light = light + all_ele;
        let tot_ele = tot_fire + tot_cold + tot_light;
        let tot_res = tot_ele + chaos;

        let tot_str = str_v + all_attr;
        let tot_dex = dex_v + all_attr;
        let tot_int = int_v + all_attr;
        let tot_attrs = tot_str + tot_dex + tot_int;

        let flat_life = life;
        let flat_mana = mana;
        // PoE2 grants +2 maximum Life per Strength and +2 maximum Mana per Intelligence.
        if life > 0.0 && tot_str > 0.0 {
            life += 2.0 * tot_str;
        }
        if mana > 0.0 && tot_int > 0.0 {
            mana += 2.0 * tot_int;
        }

        let mut insert_if = |opt_id: &Option<String>, val: f64| {
            if val > 0.0 {
                if let Some(id) = opt_id {
                    totals.insert(id.clone(), val);
                }
            }
        };

        insert_if(&self.pseudo.fire_res, tot_fire);
        insert_if(&self.pseudo.cold_res, tot_cold);
        insert_if(&self.pseudo.lightning_res, tot_light);
        insert_if(&self.pseudo.chaos_res, chaos);
        insert_if(&self.pseudo.total_ele_res, tot_ele);
        insert_if(&self.pseudo.total_res, tot_res);
        insert_if(&self.pseudo.life, life);
        insert_if(&self.pseudo.mana, mana);
        insert_if(&self.pseudo.strength, tot_str);
        insert_if(&self.pseudo.dexterity, tot_dex);
        insert_if(&self.pseudo.intelligence, tot_int);
        insert_if(&self.pseudo.all_attributes, all_attr);
        insert_if(&self.pseudo.total_attributes, tot_attrs);

        ItemPseudos {
            totals,
            flat_life,
            flat_mana,
        }
    }

    pub fn is_pseudo_covered_line(&self, text: &str) -> Option<PseudoGroup> {
        let low = text.trim().to_ascii_lowercase();
        if low.contains('\n') || is_non_player_stat_line(&low) {
            return None;
        }
        if low.contains("to all resistances")
            || low.contains("to all elemental resistances")
            || (low.contains("to fire resistance") && !low.contains("maximum fire"))
            || (low.contains("to cold resistance") && !low.contains("maximum cold"))
            || (low.contains("to lightning resistance") && !low.contains("maximum lightning"))
            || (low.contains("to chaos resistance") && !low.contains("maximum chaos"))
            || low.contains("to fire and cold resistances")
            || low.contains("to fire and lightning resistances")
            || low.contains("to cold and lightning resistances")
            || low.contains("to fire and chaos resistances")
            || low.contains("to cold and chaos resistances")
            || low.contains("to lightning and chaos resistances")
        {
            return Some(PseudoGroup::Resistance);
        }
        if low.contains("to all attributes")
            || (low.contains("to strength") && !low.contains("requirements"))
            || (low.contains("to dexterity") && !low.contains("requirements"))
            || (low.contains("to intelligence") && !low.contains("requirements"))
        {
            return Some(PseudoGroup::Attribute);
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoGroup {
    Resistance,
    Attribute,
}

fn strip_local_marker(text: &str) -> (String, bool) {
    let t = text.trim();
    if let Some(stripped) = t.strip_suffix(" (Local)") {
        (stripped.to_string(), true)
    } else if let Some(stripped) = t.strip_suffix(" (Global)") {
        (stripped.to_string(), false)
    } else {
        (t.to_string(), false)
    }
}

/// Normalizes a stat template (`+#` -> `#`, `\r\n` -> `\n`).
fn normalize_template_key(pattern: &str) -> String {
    pattern.trim().replace("\r\n", "\n").replace("+#", "#")
}

/// Lowercases a template and singularizes simple ASCII plural nouns (`Slots` -> `Slot`, `Enemies` -> `Enemy`).
fn singularize_template(template: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut word = String::new();
    let flush = |w: &mut String, dest: &mut String| {
        if w.is_empty() {
            return;
        }
        let low = w.to_ascii_lowercase();
        if low.len() >= 4 && low.ends_with("ies") {
            dest.push_str(&low[..low.len() - 3]);
            dest.push('y');
        } else if low.len() >= 4
            && low.ends_with('s')
            && !low.ends_with("ss")
            && !low.ends_with("us")
            && !low.ends_with("is")
        {
            dest.push_str(&low[..low.len() - 1]);
        } else {
            dest.push_str(&low);
        }
        w.clear();
    };
    for ch in template.chars() {
        if ch.is_ascii_alphabetic() {
            word.push(ch);
        } else {
            flush(&mut word, &mut out);
            out.push(ch);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// Fast single-pass scanner converting numeric literals to `#` while collecting their values.
/// Keeps range hyphens like `5-12` as `#-#` with `[5.0, 12.0]`, and negative signs like `-4` as `#` with `[-4.0]`.
fn extract_template_and_values(text: &str) -> (String, Vec<f64>) {
    let s = text.trim();
    let bytes = s.as_bytes();
    let mut template = String::with_capacity(s.len());
    let mut values = Vec::new();
    let mut i = 0;
    let mut prev_was_digit = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            template.push('\n');
            i += 2;
            prev_was_digit = false;
            continue;
        }

        let is_signed_num = (b == b'+' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
            || (b == b'-'
                && !prev_was_digit
                && i + 1 < bytes.len()
                && bytes[i + 1].is_ascii_digit());

        if b.is_ascii_digit() || is_signed_num {
            let start = i;
            if is_signed_num {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if let Ok(val) = s[start..i].parse::<f64>() {
                values.push(val);
            }
            template.push('#');
            prev_was_digit = true;
            continue;
        }

        // Preserve valid UTF-8 characters when copying non-numeric text.
        let ch = s[i..].chars().next().unwrap();
        template.push(ch);
        i += ch.len_utf8();
        prev_was_digit = false;
    }

    (template, values)
}

fn extract_numeric_spans(s: &str) -> Vec<(usize, usize, f64)> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut prev_was_digit = false;
    while i < bytes.len() {
        let b = bytes[i];
        let is_signed = (b == b'+' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
            || (b == b'-'
                && !prev_was_digit
                && i + 1 < bytes.len()
                && bytes[i + 1].is_ascii_digit());
        if b.is_ascii_digit() || is_signed {
            let start = i;
            if is_signed {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if let Ok(v) = s[start..i].parse::<f64>() {
                out.push((start, i, v));
            }
            prev_was_digit = true;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        i += ch.len_utf8();
        prev_was_digit = false;
    }
    out
}

fn swap_polarity(text: &str) -> Option<String> {
    if text.contains("reduced") {
        Some(text.replace("reduced", "increased"))
    } else if text.contains("increased") {
        Some(text.replace("increased", "reduced"))
    } else if text.contains("less") {
        Some(text.replace("less", "more"))
    } else if text.contains("more") {
        Some(text.replace("more", "less"))
    } else {
        None
    }
}

fn select_template<'a>(
    bucket: &'a [StatTemplateEntry],
    prefer_local: bool,
    expected_id: Option<&str>,
) -> Option<&'a StatTemplateEntry> {
    bucket
        .iter()
        .filter(|entry| expected_id.is_none_or(|id| id == entry.id))
        .min_by_key(|entry| (entry.is_local != prefer_local, entry.text.len()))
}

fn collect_alt_ids(bucket: &[StatTemplateEntry], best: &StatTemplateEntry) -> Vec<String> {
    let mut alts = Vec::new();
    for e in bucket {
        if e.is_local == best.is_local && e.id != best.id && !alts.contains(&e.id) {
            alts.push(e.id.clone());
            if alts.len() >= 3 {
                break;
            }
        }
    }
    alts
}

pub(crate) fn is_non_player_stat_line(low: &str) -> bool {
    low.contains("minion")
        || low.contains("allies")
        || low.contains("ally")
        || low.contains("presence")
        || low.contains("radius")
        || low.contains("totem")
        || low.contains("companion")
}

fn prefer_local_for_stat(item_class: &str, text: &str) -> bool {
    let c = item_class.to_ascii_lowercase();
    let is_weapon = c.contains("bow")
        || c.contains("crossbow")
        || c.contains("wand")
        || c.contains("staff")
        || c.contains("stave")
        || c.contains("sceptre")
        || c.contains("spear")
        || c.contains("mace")
        || c.contains("axe")
        || c.contains("sword")
        || c.contains("dagger")
        || c.contains("claw")
        || c.contains("flail")
        || c.contains("talisman");
    let is_shield = c.contains("shield") || c.contains("buckler") || c.contains("targe");
    let is_sceptre = c.contains("sceptre");
    let is_armour = c.contains("helmet")
        || c.contains("body armour")
        || c.contains("gloves")
        || c.contains("boots")
        || is_shield
        || c.contains("focus")
        || c.contains("foci");

    let low = text.to_ascii_lowercase();
    if low.contains("block chance") || low.contains("chance to block") {
        return is_shield;
    }
    if low.contains("to spirit") || low.contains("increased spirit") {
        return is_sceptre;
    }
    if low.contains("armour")
        || low.contains("evasion")
        || low.contains("energy shield")
        || low.contains("ward")
    {
        return is_armour;
    }
    if low.contains("physical damage")
        || low.contains("fire damage")
        || low.contains("cold damage")
        || low.contains("lightning damage")
        || low.contains("chaos damage")
        || low.contains("attack speed")
        || low.contains("critical hit chance")
        || low.contains("accuracy rating")
        || low.contains("leech")
        || low.contains("poison")
        || low.contains("bleed")
        || low.contains("reload")
    {
        return is_weapon;
    }
    is_weapon || is_armour
}

fn extract_first_number(s: &str) -> Option<f64> {
    static RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"([+-]?\d+(?:\.\d+)?)").unwrap());
    RE.captures(s)?.get(1)?.as_str().parse::<f64>().ok()
}

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, StatsError> {
    let resp = client.get(url).send().await?.error_for_status()?;
    Ok(resp.text().await?)
}

fn is_stale(path: &Path, max_age: Duration) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return true;
    };
    let Ok(modified) = meta.modified() else {
        return true;
    };
    let modified_utc: DateTime<Utc> = modified.into();
    Utc::now().signed_duration_since(modified_utc) >= max_age
}

/// Returns `%APPDATA%\poe2-price-overlay`, falling back to `.` if `APPDATA` is missing.
pub fn app_data_dir() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata).join("poe2-price-overlay")
    } else {
        PathBuf::from(".").join("poe2-price-overlay-data")
    }
}
