use crate::categories::trade_category_for_item_class;
use crate::item::{ModKind, ParsedItem, Rarity};
use crate::stats::{PseudoGroup, StatDb};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchMode {
    Broad,
    Standard,
    Narrow,
}

impl SearchMode {
    pub fn label(self) -> &'static str {
        match self {
            SearchMode::Broad => "Broad",
            SearchMode::Standard => "Standard",
            SearchMode::Narrow => "Narrow",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    pub standard_pct: f64,
    pub narrow_pct: f64,
    pub broad_pct: f64,
    pub listing_status: String,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            standard_pct: 85.0,
            narrow_pct: 90.0,
            broad_pct: 70.0,
            listing_status: "online".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilterRow {
    pub stat_id: String,
    pub label: String,
    pub value: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub option: Option<Value>,
    pub enabled: bool,
    pub kind: String,
}

const JUNK_PATTERNS: &[&str] = &[
    "reduced attribute requirements",
    "increased attribute requirements",
    "light radius",
    "stun threshold",
    "life per enemy hit",
    "mana per enemy hit",
    "life on kill",
    "mana on kill",
    "thorns",
];

pub fn is_junk_stat(label: &str, value: f64) -> bool {
    let low = label.to_ascii_lowercase();
    if JUNK_PATTERNS.iter().any(|p| low.contains(p)) {
        return true;
    }
    if low.contains("accuracy rating") && value.abs() < 100.0 {
        return true;
    }
    false
}

/// Importance ranking (lower is more important) for choosing top Broad filters.
fn importance_rank(label: &str, stat_id: &str) -> u8 {
    let l = label.to_ascii_lowercase();
    if stat_id.starts_with("pseudo.pseudo_total_elemental_resistance")
        || stat_id.starts_with("pseudo.pseudo_total_resistance")
        || l.contains("resistance")
    {
        return 1;
    }
    if l.contains("maximum life") || l.contains("total maximum life") {
        return 2;
    }
    if l.contains("movement speed") {
        return 3;
    }
    if l.contains("to level of all") || l.contains("to level of ") {
        return 4;
    }
    if l.contains("increased physical damage")
        || l.contains("increased spell damage")
        || l.contains("increased elemental damage")
        || l.contains("adds ")
    {
        return 5;
    }
    if l.contains("critical") {
        return 6;
    }
    if l.contains("attack speed") || l.contains("cast speed") {
        return 7;
    }
    if l.contains("energy shield") || l.contains("armour") || l.contains("evasion") {
        return 8;
    }
    if stat_id.contains("attribute")
        || l.contains("strength")
        || l.contains("dexterity")
        || l.contains("intelligence")
    {
        return 9;
    }
    50
}

fn round_filter_val(val: f64, pct: f64) -> f64 {
    let scaled = val * (pct / 100.0);
    if scaled >= 0.0 {
        scaled.floor().max(if val > 0.0 { 1.0 } else { 0.0 })
    } else {
        // For negative stats (e.g. -15% reduced attr req), leave some slack toward 0?
        // Actually `min` on an increased stat of `-15` scaled at 90% would be `-13.5` (less negative = stricter),
        // so multiply by larger factor or leave as ceil for min. Keeping scaled floor is simple and safe.
        scaled.floor()
    }
}

/// Builds a trade2 search JSON body and the editable `Vec<FilterRow>`.
pub fn build_query(
    item: &ParsedItem,
    stats: &StatDb,
    mode: SearchMode,
    cfg: &SearchConfig,
    overrides: Option<Vec<FilterRow>>,
) -> (Value, Vec<FilterRow>) {
    let pct = match mode {
        SearchMode::Broad => cfg.broad_pct,
        SearchMode::Standard => cfg.standard_pct,
        SearchMode::Narrow => cfg.narrow_pct,
    };

    let rows = overrides.unwrap_or_else(|| build_default_rows(item, stats, mode, pct));

    let mut query = Map::new();
    let status = if cfg.listing_status.trim().is_empty() {
        "online"
    } else {
        cfg.listing_status.trim()
    };
    query.insert("status".to_string(), json!({ "option": status }));

    // Filters object.
    let mut filters = Map::new();
    let mut type_f = Map::new();
    let mut misc_f = Map::new();
    let mut equip_f = Map::new();

    match item.rarity {
        Rarity::Unique => {
            if let Some(ref name) = item.name {
                query.insert("name".to_string(), json!(name));
            }
            if !item.base_type.is_empty() {
                query.insert("type".to_string(), json!(item.base_type));
            }
            type_f.insert("rarity".to_string(), json!({ "option": "unique" }));
            if item.corrupted {
                misc_f.insert("corrupted".to_string(), json!({ "option": "true" }));
            } else {
                misc_f.insert("corrupted".to_string(), json!({ "option": "false" }));
            }
        }
        Rarity::Currency | Rarity::Gem => {
            if !item.base_type.is_empty() {
                query.insert("type".to_string(), json!(item.base_type));
            }
        }
        _ => {
            // Rare / Magic / Normal / Other gear.
            if mode == SearchMode::Broad {
                if let Some(cat) = trade_category_for_item_class(&item.item_class) {
                    type_f.insert("category".to_string(), json!({ "option": cat }));
                } else if !item.base_type.is_empty() {
                    query.insert("type".to_string(), json!(item.base_type));
                }
            } else if !item.base_type.is_empty() {
                query.insert("type".to_string(), json!(item.base_type));
            }

            type_f.insert("rarity".to_string(), json!({ "option": "nonunique" }));

            if item.corrupted {
                misc_f.insert("corrupted".to_string(), json!({ "option": "true" }));
            } else {
                misc_f.insert("corrupted".to_string(), json!({ "option": "false" }));
            }

            if mode == SearchMode::Narrow {
                if matches!(item.rarity, Rarity::Normal | Rarity::Magic) {
                    if let Some(ilvl) = item.ilvl {
                        misc_f.insert("ilvl".to_string(), json!({ "min": ilvl.saturating_sub(2) }));
                    }
                }
                if let Some(q) = item.quality {
                    if q >= 10 {
                        misc_f.insert("quality".to_string(), json!({ "min": q }));
                    }
                }
                if item.sockets > 0 {
                    equip_f.insert("rune_sockets".to_string(), json!({ "min": item.sockets }));
                }
                if let Some(ref wp) = item.weapon_props {
                    if let Some(pdps) = wp.pdps() {
                        if pdps >= 10.0 {
                            equip_f.insert("pdps".to_string(), json!({ "min": (pdps * pct / 100.0).floor() }));
                        }
                    }
                    if let Some(edps) = wp.edps() {
                        if edps >= 10.0 {
                            equip_f.insert("edps".to_string(), json!({ "min": (edps * pct / 100.0).floor() }));
                        }
                    }
                    if let Some(dps) = wp.dps() {
                        if dps >= 10.0 {
                            equip_f.insert("dps".to_string(), json!({ "min": (dps * pct / 100.0).floor() }));
                        }
                    }
                }
                if let Some(ref ap) = item.armour_props {
                    if let Some(ar) = ap.armour {
                        if ar >= 10.0 {
                            equip_f.insert("ar".to_string(), json!({ "min": (ar * pct / 100.0).floor() }));
                        }
                    }
                    if let Some(ev) = ap.evasion {
                        if ev >= 10.0 {
                            equip_f.insert("ev".to_string(), json!({ "min": (ev * pct / 100.0).floor() }));
                        }
                    }
                    if let Some(es) = ap.energy_shield {
                        if es >= 10.0 {
                            equip_f.insert("es".to_string(), json!({ "min": (es * pct / 100.0).floor() }));
                        }
                    }
                }
            }
        }
    }

    if !type_f.is_empty() {
        filters.insert("type_filters".to_string(), json!({ "filters": type_f }));
    }
    if !misc_f.is_empty() {
        filters.insert("misc_filters".to_string(), json!({ "filters": misc_f }));
    }
    if !equip_f.is_empty() {
        filters.insert("equipment_filters".to_string(), json!({ "filters": equip_f }));
    }
    if !filters.is_empty() {
        query.insert("filters".to_string(), Value::Object(filters));
    }

    // Stat filters.
    let active_filters: Vec<Value> = rows
        .iter()
        .filter(|r| r.enabled)
        .map(|r| {
            let mut val_obj = Map::new();
            if let Some(opt) = &r.option {
                val_obj.insert("option".to_string(), opt.clone());
            } else {
                if let Some(min) = r.min {
                    val_obj.insert("min".to_string(), json!(min));
                }
                if let Some(max) = r.max {
                    val_obj.insert("max".to_string(), json!(max));
                }
            }
            json!({
                "id": r.stat_id,
                "value": Value::Object(val_obj),
                "disabled": false
            })
        })
        .collect();

    if !active_filters.is_empty() {
        let stats_block = if mode == SearchMode::Broad && active_filters.len() >= 2 {
            let min_count = (active_filters.len() - 1).max(1);
            json!([{
                "type": "count",
                "value": { "min": min_count },
                "filters": active_filters
            }])
        } else {
            json!([{
                "type": "and",
                "filters": active_filters
            }])
        };
        query.insert("stats".to_string(), stats_block);
    }

    let body = json!({
        "query": Value::Object(query),
        "sort": { "price": "asc" }
    });

    (body, rows)
}

fn build_default_rows(
    item: &ParsedItem,
    stats: &StatDb,
    mode: SearchMode,
    pct: f64,
) -> Vec<FilterRow> {
    if matches!(item.rarity, Rarity::Currency | Rarity::Gem) {
        return Vec::new();
    }

    // Uniques: Standard/Broad add no stat filters; Narrow adds variable mods at 90%.
    if item.rarity == Rarity::Unique {
        if mode != SearchMode::Narrow {
            return Vec::new();
        }
        let mut rows = Vec::new();
        for m in &item.mods {
            if let Some(sm) = stats.match_mod(m, &item.item_class) {
                let avg = primary_value(&sm.values);
                let has_range = !m.ranges.is_empty();
                let enabled = has_range && avg > 0.0;
                rows.push(FilterRow {
                    stat_id: sm.id,
                    label: m.text.replace('\n', " / "),
                    value: avg,
                    min: (avg > 0.0).then(|| round_filter_val(avg, pct)),
                    max: None,
                    option: sm.option,
                    enabled,
                    kind: m.kind.label().to_string(),
                });
            }
        }
        return rows;
    }

    let mut rows: Vec<FilterRow> = Vec::new();

    // Standard & Broad collapse resistances and attributes into pseudo totals.
    let use_pseudos = mode != SearchMode::Narrow;
    let pseudos = if use_pseudos {
        stats.pseudo_totals(item)
    } else {
        Default::default()
    };

    let mut has_ele_res_pseudo = false;
    let mut has_chaos_res_pseudo = false;
    let mut has_attr_pseudo = false;

    if use_pseudos {
        if let Some(id) = &stats.pseudo.total_ele_res {
            if let Some(&v) = pseudos.get(id) {
                has_ele_res_pseudo = true;
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: format!("+#% total Elemental Resistance"),
                    value: v,
                    min: Some(round_filter_val(v, pct)),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                });
            }
        }
        if let Some(id) = &stats.pseudo.chaos_res {
            if let Some(&v) = pseudos.get(id) {
                has_chaos_res_pseudo = true;
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: format!("+#% total to Chaos Resistance"),
                    value: v,
                    min: Some(round_filter_val(v, pct)),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                });
            }
        }
        if let Some(id) = &stats.pseudo.total_attributes {
            if let Some(&v) = pseudos.get(id) {
                has_attr_pseudo = true;
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: "+# total to Attributes".to_string(),
                    value: v,
                    min: Some(round_filter_val(v, pct)),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                });
            }
        }
    }

    for m in &item.mods {
        if !matches!(
            m.kind,
            ModKind::Explicit | ModKind::Implicit | ModKind::Fractured | ModKind::Desecrated
        ) {
            continue;
        }

        // Skip individual resistance/attribute lines if collapsed into a pseudo total.
        if use_pseudos {
            if let Some(grp) = stats.is_pseudo_covered_line(&m.text) {
                let low = m.text.to_ascii_lowercase();
                if grp == PseudoGroup::Resistance
                    && ((low.contains("chaos") && has_chaos_res_pseudo)
                        || (!low.contains("chaos") && has_ele_res_pseudo))
                {
                    continue;
                }
                if grp == PseudoGroup::Attribute && has_attr_pseudo {
                    continue;
                }
            }
        }

        if let Some(sm) = stats.match_mod(m, &item.item_class) {
            let val = primary_value(&sm.values);
            let junk = is_junk_stat(&m.text, val) || is_junk_stat(&sm.text, val);
            let fixed_implicit = m.kind == ModKind::Implicit
                && (m.ranges.is_empty()
                    || m.ranges.iter().all(|(lo, hi)| (lo - hi).abs() < f64::EPSILON));
            let enabled = match mode {
                SearchMode::Narrow => true,
                SearchMode::Standard => !junk && !fixed_implicit,
                SearchMode::Broad => !junk && m.kind != ModKind::Implicit,
            };
            let min = if sm.option.is_some() {
                None
            } else if !sm.values.is_empty() && val > 0.0 {
                Some(round_filter_val(val, pct))
            } else {
                None
            };
            rows.push(FilterRow {
                stat_id: sm.id,
                label: m.text.replace('\n', " / "),
                value: val,
                min,
                max: None,
                option: sm.option,
                enabled,
                kind: m.kind.label().to_string(),
            });
        }
    }

    if matches!(mode, SearchMode::Broad | SearchMode::Standard) {
        // Keep only the top 4 non-junk filters enabled by default so Standard rarely 0-matches.
        let mut ranked: Vec<(usize, u8)> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.enabled)
            .map(|(idx, r)| (idx, importance_rank(&r.label, &r.stat_id)))
            .collect();
        ranked.sort_by_key(|&(_, rank)| rank);
        for (i, &(idx, _)) in ranked.iter().enumerate() {
            rows[idx].enabled = i < 4;
        }
    }

    rows
}

fn primary_value(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else if values.len() == 2 {
        // Damage ranges like "Adds # to # Fire Damage" -> average.
        (values[0] + values[1]) / 2.0
    } else {
        values[0]
    }
}
