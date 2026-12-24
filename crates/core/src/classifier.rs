use crate::item::{ModKind, ParsedItem, Rarity};
use crate::query::{is_magic_or_normal_crafting_base, max_useful_ilvl};
use serde::{Deserialize, Serialize};

/// 4-way item routing pipeline matching the Frontier PoE2 engine spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemRoute {
    Stackable,
    CraftingBase,
    Unique,
    WearableRare,
}

impl ItemRoute {
    pub fn label(self) -> &'static str {
        match self {
            ItemRoute::Stackable => "Stackable",
            ItemRoute::CraftingBase => "CraftingBase",
            ItemRoute::Unique => "Unique",
            ItemRoute::WearableRare => "WearableRare",
        }
    }
}

/// Zero-API instant local pre-triage badge shown before any Trade2 network call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TriageBadge {
    Trash,
    Check,
    CraftingBase,
    HighPotential,
}

impl TriageBadge {
    pub fn label(self) -> &'static str {
        match self {
            TriageBadge::Trash => "Trash",
            TriageBadge::Check => "Check",
            TriageBadge::CraftingBase => "Crafting Base",
            TriageBadge::HighPotential => "High Potential",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriageReport {
    pub route: ItemRoute,
    pub badge: TriageBadge,
    pub score: u8,
    pub reason: String,
}

/// Routes a parsed item into one of the four specialized pricing pipelines.
pub fn classify_item(item: &ParsedItem) -> ItemRoute {
    if item.is_ninja_candidate() {
        return ItemRoute::Stackable;
    }
    if item.rarity == Rarity::Unique {
        return ItemRoute::Unique;
    }
    if is_magic_or_normal_crafting_base(item) {
        return ItemRoute::CraftingBase;
    }
    // 3-4 mod high-ilvl Rare with T1/T2 mod and open prefix or suffix -> CraftingBase.
    if item.rarity == Rarity::Rare && !item.corrupted && !item.mirrored && !item.sanctified {
        let explicit_count = item
            .mods
            .iter()
            .filter(|m| {
                matches!(
                    m.kind,
                    ModKind::Explicit | ModKind::Fractured | ModKind::Desecrated | ModKind::Crafted
                )
            })
            .count();
        let max_ilvl = max_useful_ilvl(&item.item_class);
        let high_ilvl = max_ilvl > 1 && item.ilvl.is_some_and(|l| l >= max_ilvl.saturating_sub(15));
        let has_high_tier = item
            .mods
            .iter()
            .any(|m| m.tier.is_some_and(|t| t <= 2) && m.kind != ModKind::Implicit);
        let has_open_affix = item.open_prefixes > 0 || item.open_suffixes > 0;
        if (3..=4).contains(&explicit_count) && high_ilvl && has_high_tier && has_open_affix {
            return ItemRoute::CraftingBase;
        }
    }
    ItemRoute::WearableRare
}

/// Standard uncorrupted maximum rune sockets for a PoE 2 item class.
pub fn normal_max_sockets(item_class: &str) -> u32 {
    let c = item_class.to_ascii_lowercase();
    if c.contains("body armour")
        || c.contains("bow")
        || c.contains("crossbow")
        || c.contains("staff")
        || c.contains("stave")
        || c.contains("quarterstaff")
        || c.contains("two hand sword")
        || c.contains("two hand axe")
        || c.contains("two hand mace")
    {
        2
    } else if c.contains("helmet")
        || c.contains("glove")
        || c.contains("boot")
        || c.contains("shield")
        || c.contains("buckler")
        || c.contains("focus")
        || c.contains("foci")
        || c.contains("wand")
        || c.contains("sceptre")
        || c.contains("one hand sword")
        || c.contains("one hand axe")
        || c.contains("one hand mace")
        || c.contains("spear")
        || c.contains("dagger")
        || c.contains("claw")
        || c.contains("flail")
        || c.contains("talisman")
    {
        1
    } else {
        0
    }
}

/// Returns true when an item has more rune sockets than its normal slot maximum ("Exceptional").
pub fn has_exceptional_sockets(item: &ParsedItem) -> bool {
    let m = normal_max_sockets(&item.item_class);
    m > 0 && item.sockets > m
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemArchetype {
    Attack,
    Caster,
    Generic,
}

/// Classifies an item's dominant build archetype to prune anti-synergy mods.
pub fn detect_item_archetype(item: &ParsedItem) -> ItemArchetype {
    let c = item.item_class.to_ascii_lowercase();
    let caster_slot = c.contains("wand")
        || c.contains("staff")
        || c.contains("foci")
        || c.contains("focus")
        || c.contains("sceptre");
    let martial_slot = c.contains("bow")
        || c.contains("crossbow")
        || c.contains("sword")
        || c.contains("axe")
        || c.contains("mace")
        || c.contains("quarterstaff")
        || c.contains("spear")
        || c.contains("claw")
        || c.contains("dagger")
        || c.contains("flail")
        || c.contains("quiver");
    let pdps = item
        .weapon_props
        .as_ref()
        .and_then(|w| w.pdps())
        .unwrap_or(0.0);
    let has_spell_mod = item.mods.iter().any(|m| {
        let l = m.text.to_ascii_lowercase();
        (l.contains("to level of ") && (l.contains("spell") || l.contains("minion")))
            || l.contains("increased spell damage")
            || l.contains("cast speed")
    });
    let has_attack_mod = item.mods.iter().any(|m| {
        let l = m.text.to_ascii_lowercase();
        l.contains("to level of ")
            && (l.contains("attack") || l.contains("melee") || l.contains("projectile"))
    });

    if (caster_slot || has_spell_mod) && pdps < 80.0 && !has_attack_mod {
        ItemArchetype::Caster
    } else if (martial_slot || pdps >= 60.0 || has_attack_mod) && !has_spell_mod {
        ItemArchetype::Attack
    } else {
        ItemArchetype::Generic
    }
}

/// Returns true for modifiers that do not synergize with the item's detected archetype.
pub fn is_off_archetype_mod(archetype: ItemArchetype, label: &str) -> bool {
    let l = label.to_ascii_lowercase();
    match archetype {
        ItemArchetype::Caster => {
            l.contains("damage to attacks")
                || l.contains("accuracy rating")
                || l.contains("physical attack damage leeched")
                || l.contains("increased attack speed")
        }
        ItemArchetype::Attack => {
            l.contains("spell damage")
                || l.contains("cast speed")
                || l.contains("for spells")
                || l.contains("spell critical")
        }
        ItemArchetype::Generic => false,
    }
}

/// Slot-aware meta mod importance weight (higher = more valuable to buyers in PoE2).
pub fn slot_mod_weight(item_class: &str, label: &str, stat_id: &str) -> f64 {
    let slot = item_class.to_ascii_lowercase();
    let l = label.to_ascii_lowercase();

    // Always top-priority universal mods.
    if l.contains("charm slot") {
        return 100.0;
    }
    if stat_id.starts_with("pseudo.pseudo_number_of_empty_") {
        return 90.0;
    }
    if l.contains("to level of all") || l.contains("to level of ") {
        return 95.0;
    }
    if l.contains("spirit") {
        return 92.0;
    }

    // Slot-specific weighting.
    if slot.contains("boot") {
        if l.contains("movement speed") {
            return 98.0;
        }
        if l.contains("total elemental resistance") || l.contains("resistance") {
            return 84.0;
        }
        if l.contains("maximum life") || l.contains("energy shield") {
            return 80.0;
        }
    } else if slot.contains("bow")
        || slot.contains("crossbow")
        || slot.contains("wand")
        || slot.contains("staff")
        || slot.contains("stave")
        || slot.contains("sceptre")
        || slot.contains("sword")
        || slot.contains("axe")
        || slot.contains("mace")
        || slot.contains("spear")
        || slot.contains("dagger")
        || slot.contains("claw")
        || slot.contains("flail")
        || slot.contains("talisman")
    {
        if l.contains("additional arrow") || l.contains("additional projectile") {
            return 94.0;
        }
        if l.contains("critical") {
            return 86.0;
        }
        if l.contains("increased physical damage")
            || l.contains("increased spell damage")
            || l.contains("increased elemental damage")
            || l.contains("adds ")
        {
            return 84.0;
        }
        if l.contains("attack speed") || l.contains("cast speed") {
            return 82.0;
        }
        if l.contains("gain ") && l.contains("extra") {
            return 80.0;
        }
    } else if slot.contains("ring") || slot.contains("amulet") || slot.contains("belt") {
        if l.contains("total elemental resistance") || l.contains("resistance") {
            return 88.0;
        }
        if l.contains("maximum life") || l.contains("energy shield") {
            return 84.0;
        }
        if l.contains("rarity of items found") {
            return 86.0;
        }
        if l.contains("adds ") {
            return 78.0;
        }
        if l.contains("attribute")
            || l.contains("strength")
            || l.contains("dexterity")
            || l.contains("intelligence")
        {
            return 74.0;
        }
        if l.contains("stun threshold") {
            return 60.0;
        }
    } else if slot.contains("glove") {
        if l.contains("attack speed") {
            return 88.0;
        }
        if l.contains("adds ")
            || l.contains("rarity of items found")
            || l.contains("maximum life")
            || l.contains("total elemental resistance")
            || l.contains("resistance")
        {
            return 84.0;
        }
        if l.contains("critical") {
            return 82.0;
        }
        if l.contains("energy shield") {
            return 80.0;
        }
    } else if slot.contains("jewel") {
        if l.contains("critical") || l.contains("attack speed") || l.contains("cast speed") {
            return 86.0;
        }
        if l.contains("maximum life") || l.contains("energy shield") {
            return 84.0;
        }
        if l.contains("increased ") && l.contains("damage") {
            return 78.0;
        }
    } else {
        // Helmets, Body Armours, Shields, Foci, Quivers.
        if l.contains("total elemental resistance") || l.contains("resistance") {
            return 86.0;
        }
        if l.contains("rarity of items found") {
            return 86.0;
        }
        if l.contains("maximum life") {
            return 82.0;
        }
        if l.contains("energy shield") || l.contains("evasion") || l.contains("armour") {
            return 76.0;
        }
    }

    // Generic fallbacks.
    if stat_id.starts_with("pseudo.pseudo_total_elemental_resistance")
        || stat_id.starts_with("pseudo.pseudo_total_resistance")
        || l.contains("resistance")
    {
        84.0
    } else if l.contains("maximum life") {
        80.0
    } else if l.contains("movement speed") {
        92.0
    } else if l.contains("rarity of items found") {
        76.0
    } else if l.contains("critical") || l.contains("attack speed") || l.contains("cast speed") {
        72.0
    } else if l.contains("adds ") || l.contains("increased physical") || l.contains("spell damage") {
        70.0
    } else if l.contains("energy shield") || l.contains("armour") || l.contains("evasion") {
        66.0
    } else if l.contains("stun threshold") {
        56.0
    } else if stat_id.contains("attribute")
        || l.contains("strength")
        || l.contains("dexterity")
        || l.contains("intelligence")
    {
        62.0
    } else if l.contains("mana regeneration") {
        52.0
    } else {
        20.0
    }
}

/// Zero-API instant local pre-triage score (`0..=100`) computed before any HTTP call.
pub fn triage_item(item: &ParsedItem) -> TriageReport {
    let route = classify_item(item);

    if route == ItemRoute::Stackable {
        return TriageReport {
            route,
            badge: TriageBadge::Check,
            score: 60,
            reason: "Currency / exchange ratio lookup".to_string(),
        };
    }
    if route == ItemRoute::Unique {
        let has_top_roll = item.mods.iter().any(|m| {
            !m.ranges.is_empty()
                && m.values.first().zip(m.ranges.first()).is_some_and(|(&v, &(lo, hi))| {
                    hi > lo && (v - lo) / (hi - lo) >= 0.80
                })
        });
        let score = if has_top_roll || item.sockets >= 2 { 80 } else { 58 };
        let badge = if score >= 75 {
            TriageBadge::HighPotential
        } else {
            TriageBadge::Check
        };
        let reason = if has_top_roll {
            "Unique with top-20% roll"
        } else {
            "Unique base check"
        };
        return TriageReport {
            route,
            badge,
            score,
            reason: reason.to_string(),
        };
    }

    let mut score: f64 = 15.0;
    let mut reasons: Vec<&'static str> = Vec::new();

    // Item level factor.
    let max_ilvl = max_useful_ilvl(&item.item_class);
    if max_ilvl > 1 {
        if let Some(ilvl) = item.ilvl {
            if ilvl >= max_ilvl {
                score += 18.0;
                reasons.push("max ilvl");
            } else if ilvl >= max_ilvl.saturating_sub(6) {
                score += 12.0;
                reasons.push("high ilvl");
            } else if ilvl >= max_ilvl.saturating_sub(15) {
                score += 6.0;
            }
        }
    }

    // High-tier explicit mods.
    let t1_count = item
        .mods
        .iter()
        .filter(|m| m.kind != ModKind::Implicit && m.tier == Some(1))
        .count();
    let t2_count = item
        .mods
        .iter()
        .filter(|m| m.kind != ModKind::Implicit && m.tier == Some(2))
        .count();
    if t1_count > 0 {
        score += (t1_count as f64 * 16.0).min(36.0);
        reasons.push("T1 affix");
    }
    if t2_count > 0 {
        score += (t2_count as f64 * 10.0).min(22.0);
        if t1_count == 0 {
            reasons.push("T2 affix");
        }
    }

    // Slot-weighted synergy.
    let mut mod_weights: Vec<f64> = item
        .mods
        .iter()
        .map(|m| slot_mod_weight(&item.item_class, &m.text, ""))
        .collect();
    mod_weights.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let top_sum: f64 = mod_weights.iter().take(4).sum();
    score += (top_sum / 18.0).min(26.0);

    // Signature PoE2 spikes.
    if has_exceptional_sockets(item) {
        score += 28.0;
        reasons.push("exceptional sockets");
    }
    if item
        .mods
        .iter()
        .any(|m| m.text.to_ascii_lowercase().contains("charm slot") && m.values.first().copied().unwrap_or(0.0) >= 2.0)
    {
        score += 18.0;
        reasons.push("2+ charm slots");
    }
    if let Some(ref wp) = item.weapon_props {
        if let Some(q_dps) = wp.q20_dps(item.quality, item.corrupted) {
            if q_dps >= 450.0 {
                score += 22.0;
                reasons.push("high Q20 DPS");
            } else if q_dps >= 280.0 {
                score += 10.0;
            }
        }
    }
    if let Some(ref ap) = item.armour_props {
        let es = ap.q20_es(item.quality, item.corrupted).unwrap_or(0.0);
        if es >= 450.0 {
            score += 18.0;
            reasons.push("high Q20 ES");
        }
    }
    if item.open_prefixes > 0 || item.open_suffixes > 0 {
        score += 6.0;
    }

    let final_score = score.round().clamp(0.0, 100.0) as u8;
    let badge = if route == ItemRoute::CraftingBase && final_score >= 45 {
        TriageBadge::CraftingBase
    } else if final_score >= 72 {
        TriageBadge::HighPotential
    } else if final_score >= 38 {
        TriageBadge::Check
    } else {
        TriageBadge::Trash
    };

    let reason = if reasons.is_empty() {
        if route == ItemRoute::CraftingBase {
            "Open crafting base".to_string()
        } else if badge == TriageBadge::Trash {
            "Low ilvl / weak mod synergy".to_string()
        } else {
            "Comparable mod profile".to_string()
        }
    } else {
        reasons.truncate(3);
        reasons.join(", ")
    };

    TriageReport {
        route,
        badge,
        score: final_score,
        reason,
    }
}
