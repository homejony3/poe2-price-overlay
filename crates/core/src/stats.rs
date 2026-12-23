use crate::item::{ItemMod, ModKind, ParsedItem};
use chrono::{DateTime, Duration, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const DEFAULT_USER_AGENT: &str = "poe2-price-overlay/0.1.0 (contact: matic)";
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
struct CompiledStat {
    id: String,
    text: String,
    probe: String,
    regex: Regex,
    is_local: bool,
    is_option: bool,
    options: HashMap<String, serde_json::Value>,
    placeholder_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatMatch {
    pub id: String,
    pub text: String,
    pub values: Vec<f64>,
    pub option: Option<serde_json::Value>,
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
}

#[derive(Debug, Clone)]
pub struct StatDb {
    by_type: HashMap<String, Vec<CompiledStat>>,
    by_id: HashMap<String, String>,
    pub pseudo: PseudoIds,
    pub base_types: Vec<String>,
    pub total_stats: usize,
    pub last_loaded: Option<DateTime<Utc>>,
}

impl StatDb {
    /// Parses the official `/api/trade2/data/stats` JSON payload into a compiled `StatDb`.
    pub fn from_json_str(stats_json: &str) -> Result<Self, StatsError> {
        let parsed: ApiResponse<StatGroup> = serde_json::from_str(stats_json)?;
        let mut by_type: HashMap<String, Vec<CompiledStat>> = HashMap::new();
        let mut by_id: HashMap<String, String> = HashMap::new();
        let mut pseudo = PseudoIds::default();
        let mut total_stats = 0usize;

        for group in parsed.result {
            for entry in group.entries {
                total_stats += 1;
                by_id.insert(entry.id.clone(), entry.text.clone());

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
                    }
                }

                let is_option = entry
                    .option
                    .as_ref()
                    .map(|o| !o.options.is_empty())
                    .unwrap_or(false);

                let (clean_pattern, is_local) = strip_local_marker(&entry.text);
                let placeholder_count = clean_pattern.matches('#').count();
                if let Some(regex) = compile_stat_regex(&clean_pattern, is_option) {
                    let mut options = HashMap::new();
                    if let Some(opt) = entry.option {
                        for oi in opt.options {
                            options.insert(oi.text.trim().to_ascii_lowercase(), oi.id);
                        }
                    }
                    let probe = longest_literal_chunk(&clean_pattern);
                    by_type
                        .entry(entry.stat_type.to_ascii_lowercase())
                        .or_default()
                        .push(CompiledStat {
                            id: entry.id,
                            text: entry.text,
                            probe,
                            regex,
                            is_local,
                            is_option,
                            options,
                            placeholder_count,
                        });
                }
            }
        }

        // Put non-option entries before option entries so wildcard `(.+)` never steals numeric matches.
        for list in by_type.values_mut() {
            list.sort_by_key(|s| (s.is_option, std::cmp::Reverse(s.text.len())));
        }

        Ok(Self {
            by_type,
            by_id,
            pseudo,
            base_types: Vec::new(),
            total_stats,
            last_loaded: Some(Utc::now()),
        })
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

    pub fn text_for_id(&self, id: &str) -> Option<&str> {
        self.by_id.get(id).map(|s| s.as_str())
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
                Err(e) if stats_path.exists() => {
                    let _ = e;
                    fs::read_to_string(&stats_path)?
                }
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

        // Cache static.json as well for completeness/future currency icon lookups.
        if force_refresh || is_stale(&static_path, Duration::hours(24)) {
            if let Ok(body) = fetch_text(client, STATIC_URL).await {
                let _ = fs::write(&static_path, &body);
            }
        }

        Ok(db)
    }

    /// Matches a parsed item modifier against the official stat database.
    pub fn match_mod(&self, m: &ItemMod, item_class: &str) -> Option<StatMatch> {
        let prefer_local = is_local_preferred_class(item_class);
        let primary = m.kind.stat_type_prefix();
        let mut categories = vec![primary];
        if primary != "explicit" {
            categories.push("explicit");
        }
        // Fallback for crafted/unique/etc.
        if m.kind == ModKind::Unique {
            categories.push("implicit");
        }

        // Try exact text first across preferred categories.
        for cat in &categories {
            if let Some(hit) = self.match_text_in_category(&m.text, cat, prefer_local, false) {
                return Some(hit);
            }
        }

        // Try swapping reduced <-> increased and less <-> more with negated value.
        if let Some(swapped) = swap_polarity(&m.text) {
            for cat in &categories {
                if let Some(hit) = self.match_text_in_category(&swapped, cat, prefer_local, true) {
                    return Some(hit);
                }
            }
        }

        // If multiline hybrid failed as a whole, try normalized single-line join.
        if m.text.contains('\n') {
            let space_joined = m.text.replace('\n', " ");
            for cat in &categories {
                if let Some(hit) =
                    self.match_text_in_category(&space_joined, cat, prefer_local, false)
                {
                    return Some(hit);
                }
            }
        }

        None
    }

    fn match_text_in_category(
        &self,
        text: &str,
        category: &str,
        prefer_local: bool,
        negate_values: bool,
    ) -> Option<StatMatch> {
        let list = self.by_type.get(category)?;
        let normalized = text.trim();
        let mut candidates: Vec<(bool, StatMatch)> = Vec::new();

        for stat in list {
            if !stat.probe.is_empty() && !normalized.contains(&stat.probe) {
                continue;
            }
            if let Some(caps) = stat.regex.captures(normalized) {
                if stat.is_option {
                    if stat.placeholder_count >= 1 {
                        let opt_text = caps
                            .get(1)
                            .map(|m| m.as_str().trim().to_ascii_lowercase())
                            .unwrap_or_default();
                        if let Some(opt_id) = stat.options.get(&opt_text) {
                            candidates.push((
                                stat.is_local,
                                StatMatch {
                                    id: stat.id.clone(),
                                    text: stat.text.clone(),
                                    values: Vec::new(),
                                    option: Some(opt_id.clone()),
                                },
                            ));
                        }
                    }
                    continue;
                }

                let mut vals = Vec::with_capacity(stat.placeholder_count);
                let mut ok = true;
                for idx in 1..=stat.placeholder_count {
                    match caps.get(idx).and_then(|m| m.as_str().parse::<f64>().ok()) {
                        Some(v) => vals.push(if negate_values { -v } else { v }),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    candidates.push((
                        stat.is_local,
                        StatMatch {
                            id: stat.id.clone(),
                            text: stat.text.clone(),
                            values: vals,
                            option: None,
                        },
                    ));
                }
            }
        }

        if candidates.is_empty() {
            return None;
        }
        if candidates.len() == 1 {
            return Some(candidates.remove(0).1);
        }

        // Prefer matching local/global flavor for the item class, then shorter/exact match without extra suffix.
        candidates.sort_by_key(|(is_local, sm)| {
            let local_rank = if prefer_local {
                if *is_local { 0 } else { 1 }
            } else if *is_local {
                1
            } else {
                0
            };
            (local_rank, sm.text.len())
        });
        Some(candidates.remove(0).1)
    }

    /// Computes pseudo-stat totals for resistances, life, mana, and attributes.
    pub fn pseudo_totals(&self, item: &ParsedItem) -> HashMap<String, f64> {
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

        for m in &item.mods {
            for line in m.text.lines() {
                let low = line.trim().to_ascii_lowercase();
                let first_val = extract_first_number(&low);
                let Some(val) = first_val else { continue };

                if low.contains("to all elemental resistances") {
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

        totals
    }

    pub fn is_pseudo_covered_line(&self, text: &str) -> Option<PseudoGroup> {
        let low = text.trim().to_ascii_lowercase();
        if low.contains('\n') {
            return None;
        }
        if low.contains("to all elemental resistances")
            || (low.contains("to fire resistance") && !low.contains("maximum fire"))
            || (low.contains("to cold resistance") && !low.contains("maximum cold"))
            || (low.contains("to lightning resistance") && !low.contains("maximum lightning"))
            || (low.contains("to chaos resistance") && !low.contains("maximum chaos"))
            || low.contains("to fire and cold resistances")
            || low.contains("to fire and lightning resistances")
            || low.contains("to cold and lightning resistances")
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

fn compile_stat_regex(pattern_text: &str, is_option: bool) -> Option<Regex> {
    let mut rx = String::from("^");
    let chars: Vec<char> = pattern_text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        // Allow optional '+' before '#' so `+17` matches `#` and `17` matches `+#`.
        if ch == '+' && i + 1 < chars.len() && chars[i + 1] == '#' {
            rx.push_str(if is_option { "(.+)" } else { r"([+-]?\d+(?:\.\d+)?)" });
            i += 2;
            continue;
        }
        if ch == '#' {
            rx.push_str(if is_option { "(.+)" } else { r"([+-]?\d+(?:\.\d+)?)" });
            i += 1;
            continue;
        }
        if ch == '\n' {
            rx.push_str(r"\r?\n");
            i += 1;
            continue;
        }
        let s = ch.to_string();
        rx.push_str(&regex::escape(&s));
        i += 1;
    }
    rx.push('$');
    Regex::new(&rx).ok()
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

fn is_local_preferred_class(item_class: &str) -> bool {
    let c = item_class.to_ascii_lowercase();
    c.contains("bow")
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
        || c.contains("talisman")
        || c.contains("helmet")
        || c.contains("body armour")
        || c.contains("gloves")
        || c.contains("boots")
        || c.contains("shield")
        || c.contains("buckler")
        || c.contains("focus")
}

fn longest_literal_chunk(pattern: &str) -> String {
    pattern
        .split(['#', '\n'])
        .map(|s| s.trim_start_matches('+'))
        .max_by_key(|s| s.len())
        .unwrap_or("")
        .to_string()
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
