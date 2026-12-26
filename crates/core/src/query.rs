use crate::categories::trade_category_for_item_class;
use crate::classifier::{
    catalyst_matches_mod, classify_item, detect_item_archetype, has_exceptional_sockets,
    is_off_archetype_mod, mod_offensive_side, normal_max_sockets_for_item, slot_mod_weight_scored,
    slot_mod_weight_with_meta, ItemArchetype, ItemRoute, MetaWeightContext,
};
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TradeCurrency {
    #[default]
    Any,
    Exalted,
    Divine,
    Chaos,
}

impl TradeCurrency {
    pub const OPTIONS: [Self; 4] = [Self::Any, Self::Exalted, Self::Divine, Self::Chaos];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "Any currency",
            Self::Exalted => "Exalted",
            Self::Divine => "Divine",
            Self::Chaos => "Chaos",
        }
    }

    pub(crate) fn option(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::Exalted => Some("exalted"),
            Self::Divine => Some("divine"),
            Self::Chaos => Some("chaos"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    pub standard_pct: f64,
    pub narrow_pct: f64,
    pub broad_pct: f64,
    pub listing_status: String,
    #[serde(default)]
    pub trade_currency: TradeCurrency,
    #[serde(default = "default_true")]
    pub use_pseudo: bool,
    #[serde(default)]
    pub force_base_preset: Option<bool>,
    #[serde(default)]
    pub indexed: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            standard_pct: 85.0,
            narrow_pct: 90.0,
            broad_pct: 70.0,
            listing_status: "securable".to_string(),
            trade_currency: TradeCurrency::Any,
            use_pseudo: true,
            force_base_preset: None,
            indexed: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HybridStatPart {
    pub stat_id: String,
    pub label: String,
    pub value: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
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
    #[serde(default)]
    pub affix_tag: Option<String>,
    #[serde(default)]
    pub extra_stats: Vec<HybridStatPart>,
    #[serde(default)]
    pub mod_name: Option<String>,
    #[serde(default)]
    pub inverted: bool,
    #[serde(default)]
    pub roll_bounds: Option<(f64, f64)>,
    #[serde(default)]
    pub alt_ids: Vec<String>,
}

impl FilterRow {
    pub(crate) fn trade_bounds(&self) -> (Option<f64>, Option<f64>) {
        if self.inverted {
            (self.max, self.min)
        } else {
            (self.min, self.max)
        }
    }
}

const JUNK_PATTERNS: &[&str] = &[
    "reduced attribute requirements",
    "increased attribute requirements",
    "light radius",
    "life per enemy hit",
    "mana per enemy hit",
    "life per enemy killed",
    "mana per enemy killed",
    "life on kill",
    "mana on kill",
    "stun duration on enemies",
    "reduced enemy stun threshold",
    "thorns",
];

/// Returns true when a rare item has both wearable and base/crafting value,
/// enabling a 1-click Wearable <-> Base preset switch (Awakened PoE Trade pattern).
pub fn has_dual_preset(item: &ParsedItem) -> bool {
    if item.rarity != Rarity::Rare || item.corrupted || item.mirrored || item.sanctified {
        return false;
    }
    let c = item.item_class.to_ascii_lowercase();
    if c.contains("flask")
        || c.contains("charm")
        || c.contains("tincture")
        || c.contains("map")
        || c.contains("waystone")
        || c.contains("tablet")
    {
        return false;
    }
    if classify_item(item) == ItemRoute::CraftingBase
        || item.is_fractured
        || has_exceptional_sockets(item)
        || item.quality.unwrap_or(0) > 20
    {
        return true;
    }
    let max_ilvl = max_useful_ilvl(&item.item_class);
    max_ilvl > 1 && item.ilvl.is_some_and(|l| l >= max_ilvl)
}

pub fn max_useful_ilvl(item_class: &str) -> u32 {
    let c = item_class.to_ascii_lowercase();
    if c.contains("wand") || c.contains("staff") || c.contains("stave") {
        81
    } else if c.contains("relic") {
        80
    } else if c.contains("tablet")
        || c.contains("jewel")
        || c.contains("waystone")
        || c.contains("map")
    {
        1
    } else {
        82
    }
}

/// Returns true when a Normal/Magic item should be priced as a crafting base (PoE 2 endgame rules).
pub fn is_magic_or_normal_crafting_base(item: &ParsedItem) -> bool {
    if item.corrupted || item.mirrored || item.sanctified {
        return false;
    }
    let c = item.item_class.to_ascii_lowercase();
    if c.contains("flask")
        || c.contains("charm")
        || c.contains("tincture")
        || c.contains("map")
        || c.contains("waystone")
        || c.contains("tablet")
    {
        return false;
    }
    match item.rarity {
        Rarity::Normal => true,
        Rarity::Magic => {
            if c.contains("jewel") || has_exceptional_sockets(item) {
                return true;
            }
            if item.quality.unwrap_or(0) > 20 {
                return true;
            }
            let max_ilvl = max_useful_ilvl(&item.item_class);
            if max_ilvl > 1 && item.ilvl.is_some_and(|l| l >= max_ilvl.saturating_sub(2)) {
                return true;
            }
            if item.mods.iter().any(|m| {
                m.tier.is_some_and(|t| t <= 2)
                    && m.text.lines().any(|line| {
                        !line.trim().is_empty()
                            && !is_junk_stat(line, m.values.first().copied().unwrap_or(0.0))
                    })
            }) {
                return true;
            }
            item.mods.iter().any(|m| {
                m.text.to_ascii_lowercase().contains("charm slot")
                    && m.values.first().copied().unwrap_or(0.0) >= 2.0
            })
        }
        _ => false,
    }
}

/// Returns true for discrete step-jump stats where crossing into the next value
/// (e.g. +1 -> +2 Melee Skills, 1 -> 2 Charm Slots) puts the item in a different price bracket.
pub fn is_discrete_tier_stat(label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    l.contains("to level of ")
        || l.contains("charm slot")
        || l.contains("additional arrow")
        || l.contains("additional projectile")
        || l.contains("use remaining")
        || l.contains("uses remaining")
        || l.contains("sockets")
}

fn is_exact_min_stat(label: &str, _stat_id: &str, value: f64) -> bool {
    if is_discrete_tier_stat(label) {
        return true;
    }
    value > 0.0 && value <= 5.0 && (value - value.round()).abs() < f64::EPSILON
}

fn is_redundant_local_weapon_mod(
    stat_text: &str,
    emitted_pdps: bool,
    emitted_edps: bool,
    emitted_dps: bool,
    tier: Option<u8>,
    value: f64,
) -> bool {
    let l = stat_text
        .trim()
        .trim_start_matches('+')
        .to_ascii_lowercase();
    let stripped = l.trim_end_matches(" (local)").trim();
    match stripped {
        "#% increased physical damage" | "adds # to # physical damage" => {
            emitted_pdps || emitted_dps
        }
        "adds # to # fire damage"
        | "adds # to # cold damage"
        | "adds # to # lightning damage"
        | "adds # to # chaos damage" => emitted_edps || emitted_dps,
        "#% increased attack speed" => {
            let high_tier_as = tier.is_some_and(|t| t <= 2) || (tier.is_none() && value >= 18.0);
            (emitted_pdps || emitted_edps || emitted_dps) && !high_tier_as
        }
        _ => false,
    }
}

fn is_redundant_local_armour_mod(
    stat_text: &str,
    emitted_ar: bool,
    emitted_ev: bool,
    emitted_es: bool,
) -> bool {
    let l = stat_text
        .trim()
        .trim_start_matches('+')
        .to_ascii_lowercase();
    let stripped = l.trim_end_matches(" (local)").trim();
    match stripped {
        "# to armour" | "#% increased armour" => emitted_ar,
        "# to evasion rating" | "#% increased evasion rating" => emitted_ev,
        "# to maximum energy shield" | "#% increased energy shield" => emitted_es,
        "#% increased armour and evasion" => emitted_ar || emitted_ev,
        "#% increased armour and energy shield" => emitted_ar || emitted_es,
        "#% increased evasion and energy shield" => emitted_ev || emitted_es,
        "#% increased armour, evasion and energy shield" => emitted_ar || emitted_ev || emitted_es,
        _ => false,
    }
}

fn is_caster_weapon(item: &ParsedItem) -> bool {
    matches!(
        item.item_class.trim().to_ascii_lowercase().as_str(),
        "wands" | "wand" | "sceptres" | "sceptre" | "staves" | "staff"
    )
}

fn has_weapon_dps_filter(item: &ParsedItem) -> bool {
    let Some(wp) = item.weapon_props.as_ref() else {
        return false;
    };
    let unmod = item.is_unmodifiable();
    let pdps = wp.q20_pdps(item.quality, unmod).unwrap_or(0.0);
    let edps = wp.edps().unwrap_or(0.0);
    let dps = wp.q20_dps(item.quality, unmod).unwrap_or(0.0);
    if is_caster_weapon(item) && detect_item_archetype(item) == ItemArchetype::Caster {
        return false;
    }
    dps >= 25.0 || pdps >= 20.0 || edps >= 20.0
}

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

/// Rounds filter min values to human buyer breakpoints (multiples of 5 or 10).
/// Uses tight floor() rounding for T1/near-perfect/exact crafting thresholds.
pub fn round_human_breakpoint(val: f64, pct: f64, tight: bool) -> f64 {
    let scaled = val * (pct / 100.0);
    if scaled <= 0.0 {
        return scaled.floor();
    }
    if val > 0.0 && val < 5.0 && (val - val.round()).abs() >= 1e-6 {
        return ((scaled * 100.0).floor() / 100.0).max(0.01);
    }
    if tight {
        return scaled.floor().max(if val > 0.0 { 1.0 } else { 0.0 });
    }
    if scaled >= 100.0 {
        ((scaled / 10.0).floor() * 10.0).max(10.0)
    } else if scaled >= 20.0 {
        ((scaled / 5.0).floor() * 5.0).max(5.0)
    } else {
        scaled.floor().max(if val > 0.0 { 1.0 } else { 0.0 })
    }
}

/// PoE 2 Boots Movement Speed tier cliff brackets (`35%`, `30–34%`, `25–29%`, `20–24%`).
pub fn movement_speed_bracket(val: f64) -> (f64, Option<f64>) {
    if val >= 35.0 {
        (35.0, None)
    } else if val >= 30.0 {
        (30.0, Some(34.0))
    } else if val >= 25.0 {
        (25.0, Some(29.0))
    } else if val >= 20.0 {
        (20.0, Some(24.0))
    } else {
        (round_human_breakpoint(val, 85.0, false), Some(19.0))
    }
}

/// Rounds filter max values up to human buyer breakpoints (multiples of 5 or 10).
pub fn round_up_breakpoint(val: f64, pct: f64) -> f64 {
    let scaled = val * (pct / 100.0);
    if scaled <= 0.0 {
        return scaled.ceil();
    }
    if val > 0.0 && val < 5.0 && (val - val.round()).abs() >= 1e-6 {
        return (scaled * 100.0).ceil() / 100.0;
    }
    if scaled >= 100.0 {
        (scaled / 10.0).ceil() * 10.0
    } else if scaled >= 20.0 {
        (scaled / 5.0).ceil() * 5.0
    } else {
        scaled.ceil()
    }
}

/// Estimates query complexity against GGG's unauthenticated ~100 weight ceiling
/// and disables lowest slot-weighted non-implicit filters if needed.
pub fn enforce_complexity_budget(rows: &mut [FilterRow], item_class: &str) {
    enforce_ranked_budget(rows, |r| {
        slot_mod_weight_scored(item_class, &r.label, &r.stat_id, r.value, row_tier(r), None)
    });
}

fn enforce_ranked_budget(rows: &mut [FilterRow], score: impl Fn(&FilterRow) -> f64) {
    const MAX_COMPLEXITY: usize = 90;
    let base_cost = 15usize;
    let row_cost = |r: &FilterRow| -> usize {
        if r.kind == "equip" {
            0
        } else if r.kind == "pseudo" {
            15 + 10 * (r.alt_ids.len() + r.extra_stats.len())
        } else {
            10 * (1 + r.alt_ids.len() + r.extra_stats.len())
        }
    };
    loop {
        let total: usize = base_cost
            + rows
                .iter()
                .filter(|r| r.enabled)
                .map(row_cost)
                .sum::<usize>();
        if total <= MAX_COMPLEXITY {
            break;
        }
        let drop_idx = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.enabled && r.kind != "implicit" && r.kind != "equip")
            .min_by(|(_, a), (_, b)| {
                defining_roll(a)
                    .cmp(&defining_roll(b))
                    .then_with(|| score(a).total_cmp(&score(b)))
            })
            .map(|(i, _)| i);
        match drop_idx {
            Some(i) => rows[i].enabled = false,
            None => break,
        }
    }
}

fn is_mandatory_chase_stat(label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    l.contains("to level of ")
        || l.contains("additional arrow")
        || l.contains("additional projectile")
        || l.contains("movement speed")
        || l.contains("to spirit")
        || l.contains("charm slot")
}

pub(crate) fn defining_roll(row: &FilterRow) -> bool {
    is_mandatory_chase_stat(&row.label) || row.option.is_some() || row.stat_id.contains('|')
}

fn valuable_charm_slots(label: &str, value: f64) -> bool {
    value >= 2.0 && label.to_ascii_lowercase().contains("charm slot")
}

fn accessory_role(label: &str) -> Option<ItemArchetype> {
    let lower = label.to_ascii_lowercase();
    if lower.contains("to level of ") && (lower.contains("spell") || lower.contains("minion")) {
        return Some(ItemArchetype::Caster);
    }
    if crate::stats::is_non_player_stat_line(&lower) {
        return None;
    }
    mod_offensive_side(&lower).or_else(|| {
        (lower.contains("level of all projectile") && !lower.contains("spell"))
            .then_some(ItemArchetype::Attack)
    })
}

fn prune_dominated_offence(item: &ParsedItem, rows: &mut [FilterRow]) {
    if item.rarity != Rarity::Rare
        || !trade_category_for_item_class(&item.item_class)
            .is_some_and(|class| class.starts_with("accessory.") || class == "armour.gloves")
    {
        return;
    }
    let mut attack = (0, 0.0);
    let mut caster = (0, 0.0);
    let mut caster_skills = false;
    for row in rows.iter().filter(|row| row.enabled) {
        let role = accessory_role(&row.label);
        let side = match role {
            Some(ItemArchetype::Attack) => &mut attack,
            Some(ItemArchetype::Caster) => &mut caster,
            _ => continue,
        };
        let weight = slot_mod_weight_scored(
            &item.item_class,
            &row.label,
            &row.stat_id,
            row.value,
            row_tier(row),
            None,
        );
        if weight >= 75.0 {
            let skill = row.label.to_ascii_lowercase().contains("to level of ");
            side.0 += 1;
            side.1 += weight + if skill { 25.0 } else { 0.0 };
            caster_skills |= skill && role == Some(ItemArchetype::Caster);
        }
    }
    if caster_skills
        && (item.spirit.unwrap_or_default() >= 30.0
            || rows.iter().any(|row| {
                row.enabled
                    && row.value >= 30.0
                    && row.label.to_ascii_lowercase().contains("to spirit")
            }))
    {
        caster.0 += 1;
        caster.1 += 75.0;
    }
    let dominates = |(count, score): (usize, f64), (_, opposite): (usize, f64)| {
        count >= 2 && score - opposite >= 55.0 && score >= 1.6 * opposite
    };
    let weaker = if dominates(attack, caster) {
        ItemArchetype::Caster
    } else if dominates(caster, attack) {
        ItemArchetype::Attack
    } else {
        return;
    };
    for row in rows
        .iter_mut()
        .filter(|row| row.enabled && !defining_roll(row))
    {
        if accessory_role(&row.label) == Some(weaker) {
            row.enabled = false;
        }
    }
}

struct AutoPriority {
    archetype: ItemArchetype,
    energy_shield: bool,
    skills: bool,
    spirit: bool,
    minion: bool,
    flat_attack_scales: usize,
    useful_mods: usize,
    weapon_damage: bool,
    accessory: bool,
}

impl AutoPriority {
    fn new(item: &ParsedItem) -> Self {
        let player_mods: Vec<_> = item
            .mods
            .iter()
            .flat_map(|m| m.text.lines())
            .map(str::to_ascii_lowercase)
            .collect();
        let any = |search: &str| player_mods.iter().any(|label| label.contains(search));
        let energy_shield = item
            .armour_props
            .as_ref()
            .is_some_and(|props| props.energy_shield.unwrap_or_default() >= 60.0)
            || any("increased maximum energy shield");
        let class = item.item_class.to_ascii_lowercase();
        let accessory =
            class.contains("ring") || class.contains("amulet") || class.contains("belt");
        Self {
            archetype: detect_item_archetype(item),
            energy_shield,
            skills: any("to level of "),
            spirit: any("to spirit") || item.spirit.unwrap_or_default() >= 30.0,
            minion: any("level of all minion")
                || player_mods
                    .iter()
                    .filter(|label| label.contains("minion"))
                    .count()
                    >= 2,
            flat_attack_scales: item
                .mods
                .iter()
                .filter(|m| {
                    let label = m.text.to_ascii_lowercase();
                    label.starts_with("adds ")
                        && label.contains("damage to attacks")
                        && primary_value(&m.values) >= 18.0
                })
                .count(),
            useful_mods: item
                .mods
                .iter()
                .filter(|m| {
                    let value = m.values.first().copied().unwrap_or_default();
                    slot_mod_weight_scored(&item.item_class, &m.text, "", value, m.tier, None)
                        >= 75.0
                        && !m
                            .text
                            .to_ascii_lowercase()
                            .contains("rarity of items found")
                })
                .count(),
            weapon_damage: item
                .weapon_props
                .as_ref()
                .and_then(|props| props.dps())
                .unwrap_or_default()
                >= 100.0,
            accessory,
        }
    }

    fn score(&self, item: &ParsedItem, row: &FilterRow, meta: Option<&MetaWeightContext>) -> f64 {
        let mut base = slot_mod_weight_with_meta(
            &item.item_class,
            &row.label,
            &row.stat_id,
            row.value,
            row_tier(row),
            item.catalyst_type.as_deref(),
            meta,
        );
        if item.rarity != Rarity::Rare {
            return base;
        }
        let label = row.label.to_ascii_lowercase();
        if self.minion
            && label.contains("minion")
            && (label.contains("damage") || label.contains("speed") || label.contains("critical"))
        {
            base = base.max(76.0);
        }
        if base <= 25.0 {
            return base;
        }
        let mut bonus: f64 = 0.0;
        if self.skills
            && self.spirit
            && (label.contains("to level of ") || label.contains("to spirit"))
        {
            bonus += 12.0;
        }
        if self.energy_shield
            && (label.contains("energy shield") || label.contains("movement speed"))
        {
            bonus += 10.0;
        }
        if label.contains("maximum life") && !self.energy_shield {
            bonus += 6.0;
        }
        if self.minion && (label.contains("minion") || label.contains("to spirit")) {
            bonus += 12.0;
        }
        if self.accessory
            && self.flat_attack_scales >= 2
            && label.contains("adds ")
            && label.contains("damage to attacks")
        {
            bonus += 10.0;
        }
        if self.weapon_damage && label.contains("critical") {
            bonus += 9.0;
        }
        if self.useful_mods >= 3 && row.value >= 24.0 && label.contains("rarity of items found") {
            bonus += 7.0;
        }
        if self.archetype != ItemArchetype::Generic
            && mod_offensive_side(&label) == Some(self.archetype)
            && (self.skills || self.weapon_damage || label.contains("speed"))
        {
            bonus += 7.0;
        }
        if row.stat_id == "pseudo.pseudo_total_elemental_resistance" {
            let explicit = item.mods.iter().any(|m| {
                matches!(
                    m.kind,
                    ModKind::Explicit | ModKind::Fractured | ModKind::Desecrated | ModKind::Crafted
                ) && m.text.lines().map(str::to_ascii_lowercase).any(|line| {
                    line.contains("resistance")
                        && (!line.contains("chaos")
                            || line.contains("fire")
                            || line.contains("cold")
                            || line.contains("lightning"))
                        && !crate::stats::is_non_player_stat_line(&line)
                })
            });
            if !explicit {
                return 25.0;
            }
        }
        base + bonus.min(18.0)
    }
}

fn row_tier(row: &FilterRow) -> Option<u8> {
    row.affix_tag
        .as_deref()?
        .split('+')
        .filter_map(|tag| tag.get(1..)?.parse().ok())
        .min()
}

fn is_count_slot(item_class: &str) -> bool {
    let c = item_class.to_ascii_lowercase();
    c.contains("bow")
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
        || c.contains("amulet")
        || c.contains("jewel")
}

/// Builds a trade2 search JSON body and the editable `Vec<FilterRow>`.
pub fn build_query(
    item: &ParsedItem,
    stats: &StatDb,
    mode: SearchMode,
    cfg: &SearchConfig,
    overrides: Option<Vec<FilterRow>>,
) -> (Value, Vec<FilterRow>) {
    build_query_with_meta(item, stats, mode, cfg, overrides, None)
}

/// Builds a trade2 search JSON body with optional live meta & empirical price-lift weights.
pub fn build_query_with_meta(
    item: &ParsedItem,
    stats: &StatDb,
    mode: SearchMode,
    cfg: &SearchConfig,
    overrides: Option<Vec<FilterRow>>,
    meta: Option<&MetaWeightContext>,
) -> (Value, Vec<FilterRow>) {
    let pct = match mode {
        SearchMode::Broad => cfg.broad_pct,
        SearchMode::Standard => cfg.standard_pct,
        SearchMode::Narrow => cfg.narrow_pct,
    };

    let manual = overrides.is_some();
    let mut rows = overrides.unwrap_or_else(|| {
        build_default_rows(
            item,
            stats,
            mode,
            pct,
            cfg.use_pseudo,
            meta,
            cfg.force_base_preset,
        )
    });
    if !manual {
        let priority = AutoPriority::new(item);
        enforce_ranked_budget(&mut rows, |row| priority.score(item, row, meta));
    }

    let mut query = Map::new();
    let status = if cfg.listing_status.trim().is_empty() {
        "securable"
    } else {
        cfg.listing_status.trim()
    };
    query.insert("status".to_string(), json!({ "option": status }));

    // Filters object.
    let mut filters = Map::new();
    let mut type_f = Map::new();
    let mut misc_f = Map::new();
    let mut equip_f = Map::new();
    let mut map_f = Map::new();
    let mut trade_f = Map::new();
    if let Some(currency) = cfg.trade_currency.option() {
        trade_f.insert("price".into(), json!({ "option": currency }));
    }
    // Omit server-side collapse on Instant Buyout (securable) gear/uniques so legitimate
    // multi-item crafters aren't hidden; keep collapse on non-buyout/whisper and consumables.
    if status != "securable" || matches!(item.rarity, Rarity::Currency | Rarity::Gem) {
        trade_f.insert("collapse".to_string(), json!({ "option": "true" }));
    }
    if let Some(ref idx) = cfg.indexed {
        let idx_t = idx.trim();
        if !idx_t.is_empty() {
            trade_f.insert("indexed".to_string(), json!({ "option": idx_t }));
        }
    }

    if let Some(tier) = item.map_tier {
        map_f.insert("map_tier".to_string(), json!({ "min": tier, "max": tier }));
        if mode != SearchMode::Broad {
            if let Some(iir) = item.map_iir {
                if iir >= 40 {
                    map_f.insert("map_iir".to_string(), json!({ "min": (iir * 85) / 100 }));
                }
            }
            if let Some(ps) = item.map_packsize {
                if ps >= 20 {
                    map_f.insert(
                        "map_packsize".to_string(),
                        json!({ "min": (ps * 85) / 100 }),
                    );
                }
            }
        }
    }
    if let Some(alvl) = item.area_level {
        let base_low = item.base_type.to_ascii_lowercase();
        let is_trial = base_low.contains("djinn barya") || base_low.contains("inscribed ultimatum");
        if is_trial {
            let bracket_min = if alvl >= 75 {
                75
            } else if alvl >= 60 {
                60
            } else if alvl >= 45 {
                45
            } else {
                1
            };
            misc_f.insert(
                "area_level".to_string(),
                json!({ "min": bracket_min, "max": alvl }),
            );
        } else if alvl >= 50 {
            misc_f.insert("area_level".to_string(), json!({ "min": alvl }));
        }
    }
    if item.twice_corrupted {
        misc_f.insert("twice_corrupted".to_string(), json!({ "option": "true" }));
    }
    if mode != SearchMode::Broad && has_exceptional_sockets(item) {
        equip_f.insert("rune_sockets".to_string(), json!({ "min": item.sockets }));
    }

    let route = classify_item(item);
    let crafting_base = match cfg.force_base_preset {
        Some(force) => force && mode != SearchMode::Broad,
        None => mode != SearchMode::Broad && route == ItemRoute::CraftingBase,
    };
    let max_ilvl = max_useful_ilvl(&item.item_class);

    match item.rarity {
        Rarity::Unique => {
            if let Some(ref name) = item.name {
                query.insert("name".to_string(), json!(name));
            }
            if !item.base_type.is_empty() {
                query.insert("type".to_string(), json!(item.base_type));
            }
            type_f.insert("rarity".to_string(), json!({ "option": "unique" }));
            if item.unidentified {
                misc_f.insert("identified".to_string(), json!({ "option": "false" }));
                if let Some(ut) = item.unidentified_tier {
                    misc_f.insert("unidentified_tier".to_string(), json!({ "min": ut }));
                }
            }
            if item.corrupted {
                misc_f.insert("corrupted".to_string(), json!({ "option": "true" }));
                if mode != SearchMode::Broad {
                    let norm_sock = normal_max_sockets_for_item(item);
                    if norm_sock > 0 {
                        if item.sockets >= norm_sock {
                            equip_f
                                .insert("rune_sockets".to_string(), json!({ "min": item.sockets }));
                        } else {
                            equip_f
                                .insert("rune_sockets".to_string(), json!({ "max": item.sockets }));
                        }
                    }
                }
            } else {
                misc_f.insert("corrupted".to_string(), json!({ "option": "false" }));
            }
        }
        Rarity::Currency | Rarity::Gem => {
            if !item.base_type.is_empty() {
                query.insert("type".to_string(), json!(item.base_type));
            }
            if item.rarity == Rarity::Gem {
                if let Some(lvl) = item.gem_level {
                    if lvl >= 1 {
                        misc_f.insert("gem_level".to_string(), json!({ "min": lvl }));
                    }
                }
                if let Some(q) = item.quality {
                    if q >= 10 {
                        type_f.insert("quality".to_string(), json!({ "min": q }));
                    }
                }
                if item.sockets >= 3 {
                    misc_f.insert("gem_sockets".to_string(), json!({ "min": item.sockets }));
                }
                if item.corrupted {
                    misc_f.insert("corrupted".to_string(), json!({ "option": "true" }));
                } else {
                    misc_f.insert("corrupted".to_string(), json!({ "option": "false" }));
                }
            } else if item.base_type.to_ascii_lowercase().starts_with("uncut ") {
                if let Some(lvl) = item.gem_level {
                    if lvl >= 1 {
                        misc_f.insert("gem_level".to_string(), json!({ "min": lvl, "max": lvl }));
                    }
                }
            }
        }
        _ => {
            let cls_low = item.item_class.to_ascii_lowercase();
            let is_flask_or_charm = cls_low.contains("flask") || cls_low.contains("charm");
            let is_tablet = cls_low.contains("tablet");
            let has_any_active_stat = rows.iter().any(|r| r.enabled && r.kind != "equip");
            let has_any_equip_filter = rows.iter().any(|r| r.enabled && r.kind == "equip");
            let force_exact_base = item.rarity == Rarity::Normal
                || item.unidentified
                || is_tablet
                || (is_flask_or_charm && mode != SearchMode::Broad);

            // WearableRare in Broad/Standard searches by category (e.g. ALL Two-Handed Swords).
            // Normal bases, Unidentified (Tier N), Flasks/Charms (non-Broad), CraftingBase, and Narrow use exact base.
            let use_category = !force_exact_base
                && (mode == SearchMode::Broad || (!crafting_base && mode == SearchMode::Standard))
                && (has_any_active_stat || has_any_equip_filter || item.base_type.is_empty());
            if use_category {
                if let Some(cat) = trade_category_for_item_class(&item.item_class) {
                    type_f.insert("category".to_string(), json!({ "option": cat }));
                } else if !item.base_type.is_empty() {
                    query.insert("type".to_string(), json!(item.base_type));
                }
            } else if !item.base_type.is_empty() {
                query.insert("type".to_string(), json!(item.base_type));
            }

            if crafting_base {
                let r_opt = match item.rarity {
                    Rarity::Normal => "normal",
                    Rarity::Magic => "magic",
                    _ => "nonunique",
                };
                type_f.insert("rarity".to_string(), json!({ "option": r_opt }));
                if let Some(ilvl) = item.ilvl {
                    if max_ilvl > 1 && ilvl >= max_ilvl.saturating_sub(15) {
                        type_f.insert("ilvl".to_string(), json!({ "min": ilvl.min(max_ilvl) }));
                    }
                }
                if !item.is_fractured && !item.mods.iter().any(|m| m.kind == ModKind::Fractured) {
                    misc_f.insert("fractured_item".to_string(), json!({ "option": "false" }));
                }
            } else if item.rarity == Rarity::Normal
                || item.unidentified
                || (is_flask_or_charm && matches!(item.rarity, Rarity::Magic | Rarity::Normal))
            {
                let r_opt = match item.rarity {
                    Rarity::Normal => "normal",
                    Rarity::Magic => "magic",
                    Rarity::Rare => "rare",
                    _ => "nonunique",
                };
                type_f.insert("rarity".to_string(), json!({ "option": r_opt }));
            } else {
                type_f.insert("rarity".to_string(), json!({ "option": "nonunique" }));
            }

            if item.unidentified {
                misc_f.insert("identified".to_string(), json!({ "option": "false" }));
                if let Some(ut) = item.unidentified_tier {
                    misc_f.insert("unidentified_tier".to_string(), json!({ "min": ut }));
                }
                if !type_f.contains_key("ilvl") {
                    if let Some(ilvl) = item.ilvl {
                        if max_ilvl > 1 && ilvl >= 70 {
                            type_f.insert("ilvl".to_string(), json!({ "min": ilvl.min(max_ilvl) }));
                        }
                    }
                }
            }
            if item.rarity == Rarity::Normal && !type_f.contains_key("ilvl") {
                if let Some(ilvl) = item.ilvl {
                    if max_ilvl > 1 && ilvl >= 70 {
                        type_f.insert("ilvl".to_string(), json!({ "min": ilvl.min(max_ilvl) }));
                    }
                }
            }
            if is_flask_or_charm && mode != SearchMode::Broad {
                if let Some(q) = item.quality {
                    if q >= 20 {
                        type_f.insert("quality".to_string(), json!({ "min": q }));
                    }
                }
            }

            if item.corrupted {
                misc_f.insert("corrupted".to_string(), json!({ "option": "true" }));
            } else {
                misc_f.insert("corrupted".to_string(), json!({ "option": "false" }));
            }
            if item.mirrored {
                misc_f.insert("mirrored".to_string(), json!({ "option": "true" }));
            } else {
                misc_f.insert("mirrored".to_string(), json!({ "option": "false" }));
            }
            if item.sanctified {
                misc_f.insert("sanctified".to_string(), json!({ "option": "true" }));
            } else {
                misc_f.insert("sanctified".to_string(), json!({ "option": "false" }));
            }

            // Exceptional quality (>20%) on non-Rare gear is valuable even in Standard mode.
            if mode == SearchMode::Standard && item.rarity != Rarity::Rare {
                if let Some(q) = item.quality {
                    if q > 20 {
                        type_f.insert("quality".to_string(), json!({ "min": q }));
                    }
                }
            }

            if mode == SearchMode::Narrow {
                if matches!(item.rarity, Rarity::Normal | Rarity::Magic)
                    && !type_f.contains_key("ilvl")
                {
                    if let Some(ilvl) = item.ilvl {
                        type_f.insert("ilvl".to_string(), json!({ "min": ilvl.saturating_sub(2) }));
                    }
                }
                if let Some(q) = item.quality {
                    if q >= 10 {
                        type_f.insert("quality".to_string(), json!({ "min": q }));
                    }
                }
                if item.sockets > 0 {
                    equip_f.insert("rune_sockets".to_string(), json!({ "min": item.sockets }));
                }
            }
        }
    }

    // Serialize editable weapon DPS & armour defense rows directly into equipment_filters.
    for r in rows.iter().filter(|r| r.enabled && r.kind == "equip") {
        let key = match r.stat_id.as_str() {
            "__pdps" => "pdps",
            "__edps" => "edps",
            "__dps" => "dps",
            "__ar" => "ar",
            "__ev" => "ev",
            "__es" => "es",
            "__spirit" => "spirit",
            _ => continue,
        };
        let mut vo = Map::new();
        if let Some(min) = r.min {
            vo.insert("min".to_string(), json!(min));
        }
        if let Some(max) = r.max {
            vo.insert("max".to_string(), json!(max));
        }
        if !vo.is_empty() {
            equip_f.insert(key.to_string(), Value::Object(vo));
        }
    }

    if !type_f.is_empty() {
        filters.insert("type_filters".to_string(), json!({ "filters": type_f }));
    }
    if !misc_f.is_empty() {
        filters.insert("misc_filters".to_string(), json!({ "filters": misc_f }));
    }
    if !equip_f.is_empty() {
        filters.insert(
            "equipment_filters".to_string(),
            json!({ "filters": equip_f }),
        );
    }
    if !map_f.is_empty() {
        filters.insert("map_filters".to_string(), json!({ "filters": map_f }));
    }
    if !trade_f.is_empty() {
        filters.insert("trade_filters".to_string(), json!({ "filters": trade_f }));
    }
    if !filters.is_empty() {
        query.insert("filters".to_string(), Value::Object(filters));
    }

    // Stat filters (emit primary + any unified hybrid component stats; skip equipment rows).
    let row_to_filters = |r: &FilterRow| -> Vec<Value> {
        let mut out = Vec::with_capacity(1 + r.extra_stats.len());
        let mut val_obj = Map::new();
        if let Some(opt) = &r.option {
            val_obj.insert("option".to_string(), opt.clone());
        } else {
            let (eff_min, eff_max) = r.trade_bounds();
            if let Some(min) = eff_min {
                val_obj.insert("min".to_string(), json!(min));
            }
            if let Some(max) = eff_max {
                val_obj.insert("max".to_string(), json!(max));
            }
        }
        out.push(json!({
            "id": r.stat_id,
            "value": Value::Object(val_obj),
            "disabled": false
        }));
        for es in &r.extra_stats {
            let mut evo = Map::new();
            if let Some(min) = es.min {
                evo.insert("min".to_string(), json!(min));
            }
            if let Some(max) = es.max {
                evo.insert("max".to_string(), json!(max));
            }
            out.push(json!({
                "id": es.stat_id,
                "value": Value::Object(evo),
                "disabled": false
            }));
        }
        out
    };

    let row_to_count_group = |r: &FilterRow| -> Value {
        let mut val_obj = Map::new();
        if let Some(opt) = &r.option {
            val_obj.insert("option".to_string(), opt.clone());
        } else {
            let (eff_min, eff_max) = r.trade_bounds();
            if let Some(min) = eff_min {
                val_obj.insert("min".to_string(), json!(min));
            }
            if let Some(max) = eff_max {
                val_obj.insert("max".to_string(), json!(max));
            }
        }
        let mut fs = Vec::with_capacity(1 + r.alt_ids.len());
        fs.push(json!({
            "id": r.stat_id,
            "value": Value::Object(val_obj.clone()),
            "disabled": false
        }));
        for aid in &r.alt_ids {
            fs.push(json!({
                "id": aid,
                "value": Value::Object(val_obj.clone()),
                "disabled": false
            }));
        }
        json!({
            "type": "count",
            "value": { "min": 1 },
            "filters": fs
        })
    };

    if mode != SearchMode::Broad {
        // Standard & Narrow ALWAYS require every checked modifier ("and"), so price-asc
        // never drops expensive mods like "+3 to Level of all Melee Skills".
        let mut groups: Vec<Value> = Vec::new();
        let mut active_filters: Vec<Value> = Vec::new();
        for r in rows.iter().filter(|r| r.enabled && r.kind != "equip") {
            if !r.alt_ids.is_empty() && r.extra_stats.is_empty() {
                groups.push(row_to_count_group(r));
            } else {
                active_filters.extend(row_to_filters(r));
            }
        }
        if !active_filters.is_empty() {
            groups.insert(0, json!({ "type": "and", "filters": active_filters }));
        }
        if !groups.is_empty() {
            query.insert("stats".to_string(), Value::Array(groups));
        }
    } else {
        // Broad mode keeps mandatory chase mods in an "and" group and relaxes only secondary mods.
        let mut mand: Vec<Value> = Vec::new();
        let mut opt: Vec<Value> = Vec::new();
        let mut alt_groups: Vec<Value> = Vec::new();
        for r in rows.iter().filter(|r| r.enabled && r.kind != "equip") {
            if !r.alt_ids.is_empty() && r.extra_stats.is_empty() {
                alt_groups.push(row_to_count_group(r));
            } else {
                let fs = row_to_filters(r);
                if is_mandatory_chase_stat(&r.label) || unique_roll_row(item, r).is_some() {
                    mand.extend(fs);
                } else {
                    opt.extend(fs);
                }
            }
        }
        let mut groups: Vec<Value> = Vec::new();
        if !mand.is_empty() {
            groups.push(json!({ "type": "and", "filters": mand }));
        }
        groups.extend(alt_groups);
        if opt.len() >= 2 {
            groups.push(json!({
                "type": "count",
                "value": { "min": (opt.len() - 1).max(1) },
                "filters": opt
            }));
        } else if !opt.is_empty() {
            groups.push(json!({ "type": "and", "filters": opt }));
        }
        if !groups.is_empty() {
            query.insert("stats".to_string(), Value::Array(groups));
        }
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
    allow_pseudo: bool,
    meta: Option<&MetaWeightContext>,
    force_base_preset: Option<bool>,
) -> Vec<FilterRow> {
    if matches!(item.rarity, Rarity::Currency | Rarity::Gem) {
        return Vec::new();
    }

    // Uniques: auto-enable variant/option stats, perfect rolls, top-20% rolls, and
    // all variable mods when <= 3 exist; use percent-roll-delta scaling over [lo, hi].
    if item.rarity == Rarity::Unique {
        let mut matched = Vec::new();
        for m in &item.mods {
            let prefer_explicit = m.kind == ModKind::Crafted;
            for (sm, line_text, line_ranges) in
                stats.match_mod_all_prefer_explicit(m, &item.item_class, prefer_explicit)
            {
                matched.push((m, sm, line_text, line_ranges));
            }
        }
        let var_count = matched
            .iter()
            .filter(|(m, sm, line_text, line_ranges)| {
                let is_anoint = m.kind == ModKind::Enchant
                    && line_text.to_ascii_lowercase().starts_with("allocates ");
                let is_variant =
                    (sm.id.contains('|') || sm.option.is_some()) && m.kind != ModKind::Enchant;
                !is_anoint
                    && !is_variant
                    && line_ranges.len() == 1
                    && line_ranges[0].1 > line_ranges[0].0
            })
            .count();

        let mut rows = Vec::new();
        for (m, sm, line_text, line_ranges) in matched {
            let is_anoint = m.kind == ModKind::Enchant
                && line_text.to_ascii_lowercase().starts_with("allocates ");
            let is_variant =
                (sm.id.contains('|') || sm.option.is_some()) && m.kind != ModKind::Enchant;
            let preset_roll = matches!(m.kind, ModKind::Unique | ModKind::Explicit)
                .then(|| unique_roll_key(item, &line_text))
                .flatten()
                .is_some()
                && sm.option.is_none()
                && !sm.inverted;
            let raw_bounds =
                (line_ranges.len() == 1 && line_ranges[0].1 > line_ranges[0].0).then(|| {
                    let (a, b) = line_ranges[0];
                    (a.min(b), a.max(b))
                });
            let bounds = raw_bounds.map(|(lo, hi)| if sm.inverted { (-hi, -lo) } else { (lo, hi) });
            if mode == SearchMode::Broad && !is_variant && !is_anoint && !preset_roll {
                continue;
            }
            let avg = primary_value(&sm.values);
            let is_perfect = bounds.is_some_and(|(lo, hi)| {
                if sm.inverted {
                    (avg - lo).abs() < 1e-6
                } else {
                    (avg - hi).abs() < 1e-6
                }
            });
            let is_top20 = bounds.is_some_and(|(lo, hi)| {
                if hi <= lo {
                    false
                } else if sm.inverted {
                    (hi - avg) / (hi - lo) >= 0.80
                } else {
                    (avg - lo) / (hi - lo) >= 0.80
                }
            });
            let has_range = !line_ranges.is_empty();
            let has_nonzero_roll = if sm.inverted {
                avg.abs() > 0.0
            } else {
                avg > 0.0
            };
            let enabled = if is_variant || (preset_roll && has_nonzero_roll) {
                true
            } else if is_anoint {
                false
            } else if mode == SearchMode::Narrow {
                has_range && has_nonzero_roll
            } else {
                bounds.is_some() && has_nonzero_roll && (is_perfect || is_top20 || var_count <= 3)
            };
            let (min, max) = if sm.option.is_some() || (avg <= 0.0 && !sm.inverted) {
                (None, None)
            } else if is_variant && is_discrete_tier_stat(&line_text) {
                (Some(avg.floor()), Some(avg.ceil()))
            } else if preset_roll && is_perfect && mode != SearchMode::Broad {
                (Some(avg), Some(avg))
            } else if preset_roll && avg > 0.0 {
                let frac = match mode {
                    SearchMode::Broad => 0.25,
                    SearchMode::Standard => 0.15,
                    SearchMode::Narrow => 0.10,
                };
                let (lo, hi) = bounds.unwrap_or((1.0, f64::INFINITY));
                let spread = bounds.map_or(avg, |(lo, hi)| hi - lo);
                let radius = (spread * frac).max(1.0);
                (
                    Some((avg - radius).floor().max(lo)),
                    Some((avg + radius).ceil().min(hi)),
                )
            } else if let Some((lo, hi)) = bounds {
                let (c_lo, c_hi) = (lo.min(hi), lo.max(hi));
                if is_perfect {
                    (Some(avg), Some(avg))
                } else if sm.inverted {
                    let frac = if mode == SearchMode::Narrow {
                        0.10
                    } else {
                        0.15
                    };
                    let delta_lo = (avg + (c_hi - c_lo) * frac)
                        .clamp(avg.min(c_hi), c_hi)
                        .ceil();
                    (Some(delta_lo), None)
                } else {
                    let frac = if mode == SearchMode::Narrow {
                        0.10
                    } else {
                        0.15
                    };
                    let delta_min = (avg - (c_hi - c_lo) * frac)
                        .clamp(c_lo, avg.max(c_lo))
                        .floor();
                    (Some(delta_min), None)
                }
            } else if sm.inverted && avg < 0.0 {
                (Some(-round_human_breakpoint(-avg, pct, true)), None)
            } else if avg > 0.0 {
                (Some(round_human_breakpoint(avg, pct, true)), None)
            } else {
                (None, None)
            };
            rows.push(FilterRow {
                stat_id: sm.id,
                label: line_text,
                value: avg,
                min,
                max,
                option: sm.option,
                enabled,
                kind: m.kind.label().to_string(),
                affix_tag: m.affix_tier_tag(),
                extra_stats: Vec::new(),
                mod_name: m.mod_name.clone(),
                inverted: sm.inverted,
                roll_bounds: bounds,
                alt_ids: sm.alt_ids,
            });
        }
        return rows;
    }

    let mut rows: Vec<FilterRow> = Vec::new();
    let route = classify_item(item);
    let crafting_base = match force_base_preset {
        Some(force) => force && mode != SearchMode::Broad,
        None => mode != SearchMode::Broad && route == ItemRoute::CraftingBase,
    };
    let has_any_tier = item
        .mods
        .iter()
        .any(|m| m.kind == ModKind::Explicit && m.tier.is_some());

    // Add Open Affix filter for Rare crafting bases.
    if crafting_base && item.rarity == Rarity::Rare && mode != SearchMode::Broad {
        if item.open_prefixes > 0 {
            if let Some(id) = &stats.pseudo.empty_prefix {
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: "# Empty Prefix Modifiers".to_string(),
                    value: item.open_prefixes as f64,
                    min: Some(1.0),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            }
        } else if item.open_suffixes > 0 {
            if let Some(id) = &stats.pseudo.empty_suffix {
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: "# Empty Suffix Modifiers".to_string(),
                    value: item.open_suffixes as f64,
                    min: Some(1.0),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            }
        }
    }

    // Editable, Q20-normalized weapon DPS rows (exempting pure caster weapons).
    let (mut emitted_pdps, mut emitted_edps, mut emitted_dps) = (false, false, false);
    if !crafting_base && has_weapon_dps_filter(item) {
        let wp = item.weapon_props.as_ref().unwrap();
        let unmod = item.is_unmodifiable();
        let q20_pdps = wp.q20_pdps(item.quality, unmod).unwrap_or(0.0);
        let edps = wp.edps().unwrap_or(0.0);
        let q20_dps = wp.q20_dps(item.quality, unmod).unwrap_or(0.0);
        let q_tag = if !unmod && item.quality.unwrap_or(0) < 20 {
            " (Q20)"
        } else {
            ""
        };
        let mut push_dps = |stat_id: &str, label: String, val: f64| {
            let min = Some(round_human_breakpoint(val, pct, mode == SearchMode::Narrow));
            let max = match mode {
                SearchMode::Standard => Some(round_up_breakpoint(val, 130.0)),
                SearchMode::Narrow => Some(round_up_breakpoint(val, 120.0)),
                SearchMode::Broad => None,
            };
            rows.push(FilterRow {
                stat_id: stat_id.to_string(),
                label,
                value: val.round(),
                min,
                max,
                option: None,
                enabled: true,
                kind: "equip".to_string(),
                affix_tag: None,
                extra_stats: Vec::new(),
                mod_name: None,
                inverted: false,
                roll_bounds: None,
                alt_ids: Vec::new(),
            });
        };
        if mode == SearchMode::Narrow {
            if q20_pdps >= 10.0 {
                push_dps("__pdps", format!("Physical DPS{}", q_tag), q20_pdps);
                emitted_pdps = true;
            }
            if edps >= 10.0 {
                push_dps("__edps", "Elemental DPS".to_string(), edps);
                emitted_edps = true;
            }
            if q20_dps >= 10.0 {
                push_dps("__dps", format!("Total DPS{}", q_tag), q20_dps);
                emitted_dps = true;
            }
        } else {
            let mut emitted_split = false;
            if q20_pdps >= 20.0 && q20_pdps >= 0.45 * q20_dps {
                push_dps("__pdps", format!("Physical DPS{}", q_tag), q20_pdps);
                emitted_pdps = true;
                emitted_split = true;
            }
            if edps >= 20.0 && edps >= 0.45 * q20_dps {
                push_dps("__edps", "Elemental DPS".to_string(), edps);
                emitted_edps = true;
                emitted_split = true;
            }
            if !emitted_split && q20_dps >= 25.0 {
                push_dps("__dps", format!("Total DPS{}", q_tag), q20_dps);
                emitted_dps = true;
            }
        }
    }

    // Editable, Q20-normalized armour defense rows (excluded for CraftingBase & Uniques).
    let (mut emitted_ar, mut emitted_ev, mut emitted_es) = (false, false, false);
    if !crafting_base {
        let unmod = item.is_unmodifiable();
        if let Some(ap) = item.armour_props.as_ref() {
            let q20_ar = ap.q20_ar(item.quality, unmod).unwrap_or(0.0);
            let q20_ev = ap.q20_ev(item.quality, unmod).unwrap_or(0.0);
            let q20_es = ap.q20_es(item.quality, unmod).unwrap_or(0.0);
            let (min_ar, min_ev, min_es) = if mode == SearchMode::Narrow {
                (10.0, 10.0, 10.0)
            } else {
                (50.0, 50.0, 30.0)
            };
            let mut want_ar = q20_ar >= min_ar;
            let mut want_ev = q20_ev >= min_ev;
            let mut want_es = q20_es >= min_es;
            let above_cnt = (want_ar as u8) + (want_ev as u8) + (want_es as u8);
            if mode == SearchMode::Broad && above_cnt > 1 {
                let s_ar = if want_ar { q20_ar } else { 0.0 };
                let s_ev = if want_ev { q20_ev } else { 0.0 };
                let s_es = if want_es { q20_es * 2.0 } else { 0.0 };
                let max_scaled = s_ar.max(s_ev).max(s_es);
                if want_ar && s_ar < 0.35 * max_scaled {
                    want_ar = false;
                }
                if want_ev && s_ev < 0.35 * max_scaled {
                    want_ev = false;
                }
                if want_es && s_es < 0.35 * max_scaled {
                    want_es = false;
                }
            }
            let q_tag = if !unmod && item.quality.unwrap_or(0) < 20 {
                " (Q20)"
            } else {
                ""
            };
            let mut push_def = |stat_id: &str, name: &str, val: f64| {
                rows.push(FilterRow {
                    stat_id: stat_id.to_string(),
                    label: format!("{}{}", name, q_tag),
                    value: val.round(),
                    min: Some(round_human_breakpoint(val, pct, mode == SearchMode::Narrow)),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "equip".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            };
            if want_ar {
                push_def("__ar", "Armour", q20_ar);
                emitted_ar = true;
            }
            if want_ev {
                push_def("__ev", "Evasion", q20_ev);
                emitted_ev = true;
            }
            if want_es {
                push_def("__es", "Energy Shield", q20_es);
                emitted_es = true;
            }
        }
        // Sceptre total Spirit filter (Q20-normalized when modifiable).
        if item.item_class.to_ascii_lowercase().contains("sceptre") {
            if let Some(q20_sp) = item.q20_spirit().filter(|&v| v >= 50.0) {
                let q_tag = if !unmod && item.quality.unwrap_or(0) < 20 {
                    " (Q20)"
                } else {
                    ""
                };
                rows.push(FilterRow {
                    stat_id: "__spirit".to_string(),
                    label: format!("Spirit{}", q_tag),
                    value: q20_sp.round(),
                    min: Some(round_human_breakpoint(
                        q20_sp,
                        pct,
                        mode == SearchMode::Narrow,
                    )),
                    max: None,
                    option: None,
                    enabled: true,
                    kind: "equip".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            }
        }
    }

    // Standard & Broad collapse resistances and attributes into pseudo totals (when enabled).
    let is_waystone = item.map_tier.is_some();
    let use_pseudos = allow_pseudo && mode != SearchMode::Narrow && !crafting_base && !is_waystone;
    let pseudos =
        use_pseudos.then(|| stats.item_pseudos(item.mods.iter().map(|m| m.text.as_str())));

    let mut has_ele_res_pseudo = false;
    let mut has_chaos_res_pseudo = false;
    let mut has_attr_pseudo = false;
    let mut has_life_pseudo = false;
    let mut has_mana_pseudo = false;

    if let Some(pseudos) = pseudos {
        let pseudo_max = |v: f64| -> Option<f64> {
            (mode == SearchMode::Standard).then(|| round_up_breakpoint(v, 135.0))
        };
        if let Some(id) = &stats.pseudo.total_ele_res {
            if let Some(&v) = pseudos.totals.get(id) {
                has_ele_res_pseudo = true;
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: "+#% total Elemental Resistance".to_string(),
                    value: v,
                    min: Some(round_human_breakpoint(v, pct, false)),
                    max: pseudo_max(v),
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            }
        }
        if let Some(id) = &stats.pseudo.chaos_res {
            if let Some(&v) = pseudos.totals.get(id) {
                has_chaos_res_pseudo = true;
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: "+#% total to Chaos Resistance".to_string(),
                    value: v,
                    min: Some(round_human_breakpoint(v, pct, false)),
                    max: pseudo_max(v),
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            }
        }
        if let Some(id) = &stats.pseudo.total_attributes {
            if let Some(&v) = pseudos.totals.get(id) {
                has_attr_pseudo = true;
                rows.push(FilterRow {
                    stat_id: id.clone(),
                    label: "+# total to Attributes".to_string(),
                    value: v,
                    min: Some(round_human_breakpoint(v, pct, false)),
                    max: pseudo_max(v),
                    option: None,
                    enabled: true,
                    kind: "pseudo".to_string(),
                    affix_tag: None,
                    extra_stats: Vec::new(),
                    mod_name: None,
                    inverted: false,
                    roll_bounds: None,
                    alt_ids: Vec::new(),
                });
            }
        }
        // Emit pseudo Life/Mana only when BOTH flat Life/Mana and Str/Int contribute.
        if let Some(id) = &stats.pseudo.life {
            if let Some(&v) = pseudos.totals.get(id) {
                if pseudos.flat_life > 0.0 && v > pseudos.flat_life + 0.5 {
                    has_life_pseudo = true;
                    rows.push(FilterRow {
                        stat_id: id.clone(),
                        label: "+# total maximum Life".to_string(),
                        value: v,
                        min: Some(round_human_breakpoint(v, pct, false)),
                        max: pseudo_max(v),
                        option: None,
                        enabled: true,
                        kind: "pseudo".to_string(),
                        affix_tag: None,
                        extra_stats: Vec::new(),
                        mod_name: None,
                        inverted: false,
                        roll_bounds: None,
                        alt_ids: Vec::new(),
                    });
                }
            }
        }
        if let Some(id) = &stats.pseudo.mana {
            if let Some(&v) = pseudos.totals.get(id) {
                if pseudos.flat_mana > 0.0 && v > pseudos.flat_mana + 0.5 {
                    has_mana_pseudo = true;
                    rows.push(FilterRow {
                        stat_id: id.clone(),
                        label: "+# total maximum Mana".to_string(),
                        value: v,
                        min: Some(round_human_breakpoint(v, pct, false)),
                        max: pseudo_max(v),
                        option: None,
                        enabled: true,
                        kind: "pseudo".to_string(),
                        affix_tag: None,
                        extra_stats: Vec::new(),
                        mod_name: None,
                        inverted: false,
                        roll_bounds: None,
                        alt_ids: Vec::new(),
                    });
                }
            }
        }
    }

    let archetype = detect_item_archetype(item);
    let is_boots = item.item_class.to_ascii_lowercase().contains("boot");

    for m in &item.mods {
        let is_anoint =
            m.kind == ModKind::Enchant && m.text.to_ascii_lowercase().starts_with("allocates ");
        if !is_anoint
            && !matches!(
                m.kind,
                ModKind::Explicit
                    | ModKind::Implicit
                    | ModKind::Fractured
                    | ModKind::Desecrated
                    | ModKind::Crafted
            )
        {
            continue;
        }

        struct MatchedComp {
            stat_id: String,
            label: String,
            value: f64,
            min: Option<f64>,
            max: Option<f64>,
            option: Option<Value>,
            enabled: bool,
            inverted: bool,
            roll_bounds: Option<(f64, f64)>,
            alt_ids: Vec<String>,
        }

        let prefer_explicit = !crafting_base || m.kind == ModKind::Crafted;
        let mut comps: Vec<MatchedComp> = Vec::new();
        for (sm, line_text, line_ranges) in
            stats.match_mod_all_prefer_explicit(m, &item.item_class, prefer_explicit)
        {
            // Skip individual resistance/attribute/life/mana lines if collapsed into a pseudo total.
            if use_pseudos {
                let low = line_text.to_ascii_lowercase();
                if let Some(grp) = stats.is_pseudo_covered_line(&line_text) {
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
                if ((has_life_pseudo && low.contains("to maximum life"))
                    || (has_mana_pseudo && low.contains("to maximum mana")))
                    && !low.contains('%')
                    && !crate::stats::is_non_player_stat_line(&low)
                {
                    continue;
                }
            }

            let val = primary_value(&sm.values);
            let junk = is_junk_stat(&line_text, val) || is_junk_stat(&sm.text, val);
            let is_charm_slot = line_text.to_ascii_lowercase().contains("charm slot");
            let has_range = !line_ranges.is_empty()
                && !line_ranges
                    .iter()
                    .all(|(lo, hi)| (lo - hi).abs() < f64::EPSILON);
            let fixed_implicit = m.kind == ModKind::Implicit && !has_range && !is_charm_slot;
            let skip_local_weapon = matches!(mode, SearchMode::Standard | SearchMode::Broad)
                && !crafting_base
                && m.kind != ModKind::Implicit
                && is_redundant_local_weapon_mod(
                    &sm.text,
                    emitted_pdps,
                    emitted_edps,
                    emitted_dps,
                    m.tier,
                    val,
                );
            let skip_local_armour = matches!(mode, SearchMode::Standard | SearchMode::Broad)
                && !crafting_base
                && m.kind != ModKind::Implicit
                && is_redundant_local_armour_mod(&sm.text, emitted_ar, emitted_ev, emitted_es);
            let accessory = trade_category_for_item_class(&item.item_class)
                .is_some_and(|class| class.starts_with("accessory.") || class == "armour.gloves");
            let off_archetype = !accessory && is_off_archetype_mod(archetype, &line_text);
            let enabled = if is_anoint || (is_waystone && mode != SearchMode::Narrow) {
                false
            } else if m.kind == ModKind::Implicit && valuable_charm_slots(&line_text, val) {
                true
            } else if crafting_base {
                match mode {
                    SearchMode::Narrow => true,
                    SearchMode::Standard => match m.kind {
                        ModKind::Implicit => !junk && (has_range || is_charm_slot),
                        ModKind::Explicit
                        | ModKind::Fractured
                        | ModKind::Desecrated
                        | ModKind::Crafted => {
                            if has_any_tier {
                                !junk && m.tier.is_some_and(|t| t <= 2)
                            } else {
                                !junk
                            }
                        }
                        _ => !junk,
                    },
                    SearchMode::Broad => !junk && m.kind != ModKind::Implicit,
                }
            } else {
                match mode {
                    SearchMode::Narrow => true,
                    SearchMode::Standard => {
                        !junk
                            && !off_archetype
                            && !fixed_implicit
                            && !skip_local_weapon
                            && !skip_local_armour
                    }
                    SearchMode::Broad => {
                        !junk
                            && !off_archetype
                            && !skip_local_weapon
                            && !skip_local_armour
                            && m.kind != ModKind::Implicit
                    }
                }
            };
            let discrete = is_discrete_tier_stat(&line_text) || is_discrete_tier_stat(&sm.text);
            let is_boots_ms =
                is_boots && line_text.to_ascii_lowercase().contains("movement speed") && val > 0.0;
            let is_exact = is_exact_min_stat(&line_text, &sm.id, val);
            let is_t1 = m.tier == Some(1);
            let (eff_pct, tight) = if is_exact {
                (100.0, true)
            } else if crafting_base && mode == SearchMode::Standard {
                (90.0, true)
            } else if is_t1 && mode == SearchMode::Standard {
                (92.0, true)
            } else {
                (pct, false)
            };
            let (min, max) =
                if sm.option.is_some() || sm.values.is_empty() || (val <= 0.0 && !sm.inverted) {
                    (None, None)
                } else if sm.inverted && val < 0.0 {
                    (Some(-round_human_breakpoint(-val, eff_pct, tight)), None)
                } else if is_boots_ms {
                    let (lo, hi) = movement_speed_bracket(val);
                    (Some(lo), if mode == SearchMode::Broad { None } else { hi })
                } else if discrete {
                    (Some(val.floor()), Some(val.ceil()))
                } else if crafting_base
                    && mode == SearchMode::Standard
                    && line_ranges.len() == 1
                    && line_ranges[0].0 > 0.0
                {
                    // Crafting bases search the exact tier floor so high rolls still match all same-tier bases.
                    (Some(line_ranges[0].0.floor()), None)
                } else {
                    // De-scale catalyzed roll values in Standard only on plain Ctrl+C (Ctrl+Alt+C is already unscaled).
                    let cat_q = item.quality.unwrap_or(0);
                    let eff_val = if mode == SearchMode::Standard
                        && !crafting_base
                        && !has_any_tier
                        && cat_q > 0
                        && item
                            .catalyst_type
                            .as_deref()
                            .is_some_and(|cat| catalyst_matches_mod(cat, &line_text))
                    {
                        val / (1.0 + cat_q as f64 / 100.0)
                    } else {
                        val
                    };
                    let mut min_v = round_human_breakpoint(eff_val, eff_pct, tight);
                    if !crafting_base && mode == SearchMode::Standard && line_ranges.len() == 1 {
                        let lo = line_ranges[0].0;
                        let lo_bp = round_human_breakpoint(lo, 100.0, false);
                        if lo_bp > min_v && lo_bp <= eff_val {
                            min_v = lo_bp;
                        }
                    }
                    let max_v = if mode == SearchMode::Broad || crafting_base || m.tier == Some(1) {
                        None
                    } else if line_ranges.len() == 1 && line_ranges[0].1 > line_ranges[0].0 {
                        let (lo, hi) = line_ranges[0];
                        if hi < 5.0
                            && ((hi - hi.round()).abs() >= 1e-6 || (lo - lo.round()).abs() >= 1e-6)
                        {
                            Some((hi * 100.0).ceil() / 100.0)
                        } else {
                            Some(hi.ceil())
                        }
                    } else if line_ranges.len() == 2 {
                        Some(((line_ranges[0].1 + line_ranges[1].1) / 2.0).ceil())
                    } else if mode == SearchMode::Standard {
                        Some(round_up_breakpoint(val, 125.0))
                    } else {
                        Some(round_up_breakpoint(val, 115.0))
                    };
                    (Some(min_v), max_v)
                };

            let bounds =
                (line_ranges.len() == 1 && line_ranges[0].1 > line_ranges[0].0).then(|| {
                    let (a, b) = line_ranges[0];
                    if sm.inverted {
                        (-b, -a)
                    } else {
                        (a.min(b), a.max(b))
                    }
                });
            comps.push(MatchedComp {
                stat_id: sm.id,
                label: line_text,
                value: val,
                min,
                max,
                option: sm.option,
                enabled,
                inverted: sm.inverted,
                roll_bounds: bounds,
                alt_ids: sm.alt_ids,
            });
        }

        if comps.is_empty() {
            continue;
        }
        let tag = m.affix_tier_tag();
        let can_group = comps.len() >= 2
            && comps.iter().all(|c| c.option.is_none() && !c.inverted)
            && !comps.iter().any(|c| {
                rows.iter()
                    .any(|r| r.option.is_none() && r.stat_id == c.stat_id)
            });
        if can_group {
            let mut it = comps.into_iter();
            let first = it.next().unwrap();
            let rest: Vec<MatchedComp> = it.collect();
            let mut label_lines = vec![first.label];
            let mut extra_stats = Vec::with_capacity(rest.len());
            let mut all_enabled = first.enabled;
            for c in rest {
                all_enabled &= c.enabled;
                label_lines.push(c.label.clone());
                extra_stats.push(HybridStatPart {
                    stat_id: c.stat_id,
                    label: c.label,
                    value: c.value,
                    min: c.min,
                    max: c.max,
                });
            }
            rows.push(FilterRow {
                stat_id: first.stat_id,
                label: label_lines.join("\n"),
                value: first.value,
                min: first.min,
                max: first.max,
                option: first.option,
                enabled: all_enabled,
                kind: m.kind.label().to_string(),
                affix_tag: tag,
                extra_stats,
                mod_name: m.mod_name.clone(),
                inverted: first.inverted,
                roll_bounds: first.roll_bounds,
                alt_ids: first.alt_ids,
            });
            continue;
        }

        for c in comps {
            if c.option.is_none() {
                if let Some(pos) = rows
                    .iter()
                    .position(|r| r.option.is_none() && r.stat_id == c.stat_id)
                {
                    // If the existing row was a unified hybrid affix, split its extra parts out
                    // before summing the colliding stat_id (e.g. Bloodthirsty + Conqueror's).
                    if !rows[pos].extra_stats.is_empty() {
                        let detached = std::mem::take(&mut rows[pos].extra_stats);
                        if let Some(first_line) = rows[pos].label.lines().next() {
                            rows[pos].label = first_line.to_string();
                        }
                        let d_kind = rows[pos].kind.clone();
                        let d_tag = rows[pos].affix_tag.clone();
                        let d_name = rows[pos].mod_name.clone();
                        let d_en = rows[pos].enabled;
                        for es in detached {
                            rows.push(FilterRow {
                                stat_id: es.stat_id,
                                label: es.label,
                                value: es.value,
                                min: es.min,
                                max: es.max,
                                option: None,
                                enabled: d_en,
                                kind: d_kind.clone(),
                                affix_tag: d_tag.clone(),
                                extra_stats: Vec::new(),
                                mod_name: d_name.clone(),
                                inverted: false,
                                roll_bounds: None,
                                alt_ids: Vec::new(),
                            });
                        }
                    }

                    let existing = &mut rows[pos];
                    existing.value += c.value;
                    existing.min = (existing.value > 0.0)
                        .then(|| round_human_breakpoint(existing.value, pct, false));
                    existing.max = None;
                    existing.enabled |= c.enabled;
                    if let Some(ref new_tag) = tag {
                        match existing.affix_tag.as_mut() {
                            Some(cur) if !cur.split('+').any(|t| t == new_tag.as_str()) => {
                                cur.push('+');
                                cur.push_str(new_tag);
                            }
                            None => existing.affix_tag = Some(new_tag.clone()),
                            _ => {}
                        }
                    }
                    continue;
                }
            }

            rows.push(FilterRow {
                stat_id: c.stat_id,
                label: c.label,
                value: c.value,
                min: c.min,
                max: c.max,
                option: c.option,
                enabled: c.enabled,
                kind: m.kind.label().to_string(),
                affix_tag: tag.clone(),
                extra_stats: Vec::new(),
                mod_name: m.mod_name.clone(),
                inverted: c.inverted,
                roll_bounds: c.roll_bounds,
                alt_ids: c.alt_ids,
            });
        }
    }

    if !crafting_base && matches!(mode, SearchMode::Broad | SearchMode::Standard) {
        prune_dominated_offence(item, &mut rows);
        let priority = AutoPriority::new(item);
        // Keep top 4-5 slot/value/tier/catalyst-scored filters; skip < 60.0 once >= 2 are enabled.
        let cap = if mode == SearchMode::Standard && is_count_slot(&item.item_class) {
            5
        } else {
            4
        };
        let mut ranked: Vec<(usize, f64)> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.enabled && r.kind != "equip")
            .map(|(idx, r)| (idx, priority.score(item, r, meta)))
            .collect();
        ranked.sort_by(|a, b| {
            defining_roll(&rows[b.0])
                .cmp(&defining_roll(&rows[a.0]))
                .then_with(|| b.1.total_cmp(&a.1))
        });
        let mut enabled_cnt = 0usize;
        for &(idx, score) in &ranked {
            let keep = valuable_charm_slots(&rows[idx].label, rows[idx].value)
                || (enabled_cnt < cap && (enabled_cnt < 2 || score >= 60.0));
            rows[idx].enabled = keep;
            if keep {
                enabled_cnt += 1;
            }
        }
    }

    rows
}

/// Returns mod lines that could not be mapped to any Trade2 stat ID (for UI warning banners).
pub fn find_unmatched_mods(item: &ParsedItem, stats: &StatDb) -> Vec<String> {
    if matches!(item.rarity, Rarity::Currency | Rarity::Gem) {
        return Vec::new();
    }
    let crafting_base = classify_item(item) == ItemRoute::CraftingBase;
    let mut out = Vec::new();
    for m in &item.mods {
        if m.kind == ModKind::Rune || m.kind == ModKind::Enchant {
            continue;
        }
        let prefer_explicit = !crafting_base || m.kind == ModKind::Crafted;
        if stats
            .match_mod_all_prefer_explicit(m, &item.item_class, prefer_explicit)
            .is_empty()
        {
            for line in m.text.lines() {
                let t = line.trim();
                if !t.is_empty() && !(t.starts_with('(') && t.ends_with(')')) {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

pub(crate) fn primary_value(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else if values.len() == 2 {
        // Damage ranges like "Adds # to # Fire Damage" -> average.
        (values[0] + values[1]) / 2.0
    } else {
        values[0]
    }
}

fn unique_roll_key(item: &ParsedItem, label: &str) -> Option<&'static str> {
    let text = label.to_ascii_lowercase();
    match (item.name.as_deref()?, item.base_type.as_str()) {
        ("Astramentis", "Stellar Amulet") if text.ends_with("to all attributes") => {
            Some("All attributes")
        }
        ("Ingenuity", "Utility Belt") if text.ends_with("from left equipped ring") => {
            Some("Left ring effect")
        }
        ("Ingenuity", "Utility Belt") if text.ends_with("from right equipped ring") => {
            Some("Right ring effect")
        }
        ("Ingenuity", "Utility Belt") if text.ends_with("from equipped rings") => {
            Some("Legacy ring effect")
        }
        _ => None,
    }
}

fn unique_roll_row(item: &ParsedItem, row: &FilterRow) -> Option<&'static str> {
    (item.rarity == Rarity::Unique && matches!(row.kind.as_str(), "unique" | "explicit"))
        .then(|| unique_roll_key(item, &row.label))
        .flatten()
}

/// Describes the unique-specific roll filters currently enabled in the editor.
pub fn unique_roll_filters(item: &ParsedItem, rows: &[FilterRow]) -> Vec<&'static str> {
    rows.iter()
        .filter(|row| row.enabled)
        .filter_map(|row| unique_roll_row(item, row))
        .collect()
}
