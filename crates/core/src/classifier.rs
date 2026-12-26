use crate::item::{ModKind, ParsedItem, Rarity};
use crate::ninja::BuildMetaSnapshot;
use crate::observations::ClassTrend;
use crate::query::{is_junk_stat, is_magic_or_normal_crafting_base, max_useful_ilvl};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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
    // PoE 2 endgame Rare CraftingBase rules:
    // clean 3-4 mod high-ilvl Rare (2-3 mod Jewel) with open affix, no dead/junk/low-tier filler
    // (unless anchored by a fractured T1/T2 desirable mod), and real desirable T1/T2 affixes.
    if item.rarity == Rarity::Rare && !item.corrupted && !item.mirrored && !item.sanctified {
        let c = item.item_class.to_ascii_lowercase();
        let non_craftable = ["flask", "charm", "tincture", "map", "waystone", "tablet"]
            .iter()
            .any(|k| c.contains(k));
        if non_craftable {
            return ItemRoute::WearableRare;
        }
        let is_jewel = c.contains("jewel");
        let explicit_mods: Vec<_> = item
            .mods
            .iter()
            .filter(|m| {
                matches!(
                    m.kind,
                    ModKind::Explicit | ModKind::Fractured | ModKind::Desecrated | ModKind::Crafted
                )
            })
            .collect();
        let explicit_count = explicit_mods.len();
        let count_ok = if is_jewel {
            (2..=3).contains(&explicit_count)
        } else {
            (3..=4).contains(&explicit_count)
        };
        let has_open_affix = item.open_prefixes > 0 || item.open_suffixes > 0;
        if count_ok && has_open_affix {
            let max_ilvl = max_useful_ilvl(&item.item_class);
            let high_ilvl =
                max_ilvl > 1 && item.ilvl.is_some_and(|l| l >= max_ilvl.saturating_sub(2));
            let mut good_high_tier = 0usize;
            let mut has_chase_t1_t2 = false;
            let mut has_fractured_good = false;
            let mut dead_mods = 0usize;

            for m in &explicit_mods {
                let first_val = m.values.first().copied().unwrap_or(0.0);
                let non_empty_lines: Vec<&str> = m
                    .text
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let all_junk = !non_empty_lines.is_empty()
                    && non_empty_lines
                        .iter()
                        .all(|line| is_junk_stat(line, first_val));
                let best_weight = non_empty_lines
                    .iter()
                    .filter(|line| !is_junk_stat(line, first_val))
                    .map(|line| slot_mod_weight(&item.item_class, line, ""))
                    .fold(0.0_f64, f64::max);
                let discrete = {
                    let l = m.text.to_ascii_lowercase();
                    l.contains("to level of ") || l.contains("charm slot")
                };
                let desirable = !all_junk && (best_weight >= 60.0 || discrete);
                let is_high_tier = m.tier.is_some_and(|t| t <= 2);

                if is_high_tier && desirable {
                    good_high_tier += 1;
                    if best_weight >= 85.0 || discrete {
                        has_chase_t1_t2 = true;
                    }
                    if m.kind == ModKind::Fractured {
                        has_fractured_good = true;
                    }
                } else if m.kind != ModKind::Fractured
                    && (all_junk || m.tier.is_some_and(|t| t >= 5))
                {
                    dead_mods += 1;
                }
            }

            let endgame_base = high_ilvl
                || is_jewel
                || has_exceptional_sockets(item)
                || item.quality.unwrap_or(0) > 20
                || has_fractured_good;
            let is_upper_count =
                (!is_jewel && explicit_count == 4) || (is_jewel && explicit_count == 3);
            let mod_quality_ok = if is_upper_count {
                good_high_tier >= 2 || has_fractured_good
            } else {
                good_high_tier >= 2 || has_chase_t1_t2 || has_fractured_good
            };
            if endgame_base && (dead_mods == 0 || has_fractured_good) && mod_quality_ok {
                return ItemRoute::CraftingBase;
            }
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
        || c.contains("talisman")
    {
        2
    } else if c.contains("helmet")
        || c.contains("glove")
        || c.contains("boot")
        || c.contains("shield")
        || c.contains("buckler")
        || c.contains("targe")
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
    {
        1
    } else {
        0
    }
}

/// Normal maximum sockets taking known PoE 2 Unique socket exceptions into account.
pub fn normal_max_sockets_for_item(item: &ParsedItem) -> u32 {
    if item.rarity == Rarity::Unique {
        if let Some(ref name) = item.name {
            match name.trim().to_ascii_lowercase().as_str() {
                "darkness enthroned" => return 2,
                "morior invictus" => return 4,
                "atziri's splendour" => return 6,
                "mahuxotl's machination" => return 2,
                _ => {}
            }
        }
    }
    normal_max_sockets(&item.item_class)
}

/// Returns true when an item has more rune sockets than its normal slot maximum ("Exceptional").
pub fn has_exceptional_sockets(item: &ParsedItem) -> bool {
    let m = normal_max_sockets_for_item(item);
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
    let caster_slot = matches!(
        c.trim(),
        "wand" | "wands" | "staff" | "staves" | "foci" | "focus" | "sceptre" | "sceptres"
    );
    let martial_slot = c.contains("bow")
        || c.contains("crossbow")
        || c.contains("sword")
        || c.contains("axe")
        || c.contains("mace")
        || matches!(
            c.trim(),
            "quarterstaff" | "quarterstaves" | "warstaff" | "warstaves"
        )
        || c.contains("spear")
        || c.contains("claw")
        || c.contains("dagger")
        || c.contains("flail")
        || c.contains("talisman")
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
    let has_skill_attack_mod = item.mods.iter().any(|m| {
        let l = m.text.to_ascii_lowercase();
        l.contains("to level of ")
            && (l.contains("attack") || l.contains("melee") || l.contains("projectile"))
    });
    let has_attack_mod = has_skill_attack_mod
        || item.mods.iter().any(|m| {
            let l = m.text.to_ascii_lowercase();
            (l.contains("adds ") && l.contains("damage to attacks"))
                || l.contains("elemental damage with attacks")
        });

    if pdps < 80.0
        && ((caster_slot && !has_skill_attack_mod)
            || (!martial_slot && has_spell_mod && !has_attack_mod))
    {
        ItemArchetype::Caster
    } else if martial_slot || ((pdps >= 60.0 || has_attack_mod) && !has_spell_mod) {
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

/// Returns true when a jewellery catalyst type boosts the given modifier line.
pub fn catalyst_matches_mod(catalyst: &str, mod_text: &str) -> bool {
    let c = catalyst.to_ascii_lowercase();
    let m = mod_text.to_ascii_lowercase();
    if c.contains("life") {
        m.contains("life")
    } else if c.contains("mana") {
        m.contains("mana")
    } else if c.contains("defence") || c.contains("carapace") {
        m.contains("armour") || m.contains("evasion") || m.contains("energy shield")
    } else if c.contains("attribute") || c.contains("adaptive") {
        m.contains("strength")
            || m.contains("dexterity")
            || m.contains("intelligence")
            || m.contains("all attributes")
    } else if c.contains("resistance") {
        m.contains("resistance")
    } else if c.contains("fire") {
        m.contains("fire")
    } else if c.contains("cold") {
        m.contains("cold")
    } else if c.contains("lightning") {
        m.contains("lightning")
    } else if c.contains("chaos") {
        m.contains("chaos")
    } else if c.contains("physical") {
        m.contains("physical")
    } else if c.contains("speed") {
        m.contains("attack speed") || m.contains("cast speed") || m.contains("movement speed")
    } else if c.contains("caster") {
        m.contains("spell") || m.contains("cast speed")
    } else if c.contains("attack") {
        m.contains("attack") || m.contains("accuracy")
    } else {
        false
    }
}

/// Identifies whether a modifier is strictly Attack-aligned or Caster-aligned for conflict pruning.
pub fn mod_offensive_side(label: &str) -> Option<ItemArchetype> {
    let l = label.to_ascii_lowercase();
    if l.contains("damage to attacks")
        || l.contains("increased attack speed")
        || l.contains("accuracy rating")
        || l.contains("elemental damage with attacks")
        || l.contains("level of all melee")
        || l.contains("level of all attack")
        || l.contains("bow damage")
    {
        Some(ItemArchetype::Attack)
    } else if l.contains("increased cast speed")
        || l.contains("increased spell damage")
        || l.contains("for spells")
        || l.contains("spell critical")
        || l.contains("level of all spell")
    {
        Some(ItemArchetype::Caster)
    } else {
        None
    }
}

/// Slot-aware meta mod importance weight (higher = more valuable to buyers in PoE2).
pub fn slot_mod_weight(item_class: &str, label: &str, stat_id: &str) -> f64 {
    slot_mod_weight_scored(item_class, label, stat_id, 0.0, None, None)
}

/// Value-, tier-, and catalyst-aware meta mod importance score for PoE 2 items.
pub fn slot_mod_weight_scored(
    item_class: &str,
    label: &str,
    stat_id: &str,
    value: f64,
    tier: Option<u8>,
    catalyst_type: Option<&str>,
) -> f64 {
    let slot = item_class.to_ascii_lowercase();
    let l = label.to_ascii_lowercase();
    let has_val = value.is_finite() && value > 0.0;

    let mut score: f64 = if l.contains("charm slot") {
        if has_val && value >= 2.0 {
            100.0
        } else {
            95.0
        }
    } else if stat_id.starts_with("pseudo.pseudo_number_of_empty_") {
        90.0
    } else if l.contains("to level of all") || l.contains("to level of ") {
        if slot.contains("amulet") {
            98.0
        } else if slot.contains("glove") && l.contains("melee") {
            97.0
        } else {
            95.0
        }
    } else if l.contains("spirit") {
        if slot.contains("sceptre") {
            94.0
        } else if has_val && value >= 30.0 {
            96.0
        } else {
            86.0
        }
    } else if has_val
        && (stat_id.starts_with("pseudo.pseudo_total_elemental_resistance")
            || l.contains("total elemental resistance"))
    {
        if slot.contains("jewel") {
            if value >= 10.0 {
                80.0
            } else {
                40.0
            }
        } else if value < 36.0 {
            34.0
        } else if value < 60.0 {
            76.0
        } else if value < 90.0 {
            88.0
        } else {
            94.0
        }
    } else if has_val
        && (stat_id.starts_with("pseudo.pseudo_total_chaos_resistance")
            || l.contains("total to chaos resistance"))
    {
        if value < 15.0 {
            45.0
        } else if value < 24.0 {
            74.0
        } else {
            88.0
        }
    } else if has_val
        && (stat_id.starts_with("pseudo.pseudo_total_attributes")
            || l.contains("total to attributes"))
    {
        if value < 35.0 {
            44.0
        } else if value < 60.0 {
            76.0
        } else {
            88.0
        }
    } else if slot.contains("boot") {
        if l.contains("movement speed") {
            if !has_val || value >= 35.0 {
                100.0
            } else if value >= 25.0 {
                98.0
            } else if value >= 15.0 {
                88.0
            } else {
                60.0
            }
        } else if l.contains("total elemental resistance") || l.contains("resistance") {
            84.0
        } else if l.contains("maximum life") {
            if has_val && value < 60.0 {
                52.0
            } else if has_val && value >= 100.0 {
                92.0
            } else {
                82.0
            }
        } else if l.contains("energy shield") {
            80.0
        } else {
            20.0
        }
    } else if slot.contains("quiver") {
        if l.contains("adds ") {
            if !has_val || value >= 10.0 {
                90.0
            } else {
                55.0
            }
        } else if l.contains("bow damage") || l.contains("attack speed") || l.contains("critical") {
            89.0
        } else {
            25.0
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
            94.0
        } else if l.contains("gain ") && l.contains("extra") {
            90.0
        } else if l.contains("elemental damage with attacks") {
            if !has_val || value >= 60.0 {
                88.0
            } else {
                68.0
            }
        } else if l.contains("critical") {
            86.0
        } else if l.contains("increased physical damage")
            || l.contains("increased spell damage")
            || l.contains("increased elemental damage")
            || l.contains("adds ")
        {
            84.0
        } else if l.contains("attack speed") || l.contains("cast speed") {
            82.0
        } else {
            20.0
        }
    } else if slot.contains("ring") || slot.contains("amulet") || slot.contains("belt") {
        let is_ring = slot.contains("ring");
        let is_amulet = slot.contains("amulet");
        let is_belt = slot.contains("belt");

        if l.contains("adds ") && l.contains("physical") && l.contains("attack") {
            if !has_val || value >= 10.0 {
                95.0
            } else if value >= 7.0 {
                86.0
            } else if value >= 5.0 {
                74.0
            } else {
                22.0
            }
        } else if l.contains("adds ")
            && (l.contains("cold")
                || l.contains("lightning")
                || l.contains("fire")
                || l.contains("chaos"))
            && l.contains("attack")
        {
            if !has_val || value >= 18.0 {
                91.0
            } else if value >= 12.0 {
                84.0
            } else if value >= 7.0 {
                70.0
            } else {
                20.0
            }
        } else if l.contains("rarity of items found") {
            if has_val && value < 16.0 {
                48.0
            } else if has_val && value >= 24.0 {
                93.0
            } else {
                84.0
            }
        } else if l.contains("maximum life") {
            if has_val && value < 55.0 {
                45.0
            } else if has_val && value < 80.0 {
                68.0
            } else if has_val && value >= 110.0 {
                92.0
            } else {
                84.0
            }
        } else if is_amulet && l.contains("increased maximum energy shield") {
            if !has_val || value >= 20.0 {
                92.0
            } else {
                72.0
            }
        } else if l.contains("energy shield") {
            78.0
        } else if l.contains("maximum mana") {
            if has_val && value >= 130.0 {
                88.0
            } else if has_val && value >= 90.0 {
                74.0
            } else if has_val {
                35.0
            } else {
                62.0
            }
        } else if is_ring
            && (l.contains("elemental damage with attacks")
                || (l.contains("increased ")
                    && (l.contains("fire damage")
                        || l.contains("cold damage")
                        || l.contains("lightning damage")
                        || l.contains("elemental damage"))))
        {
            if !has_val || value >= 22.0 {
                86.0
            } else {
                62.0
            }
        } else if l.contains("attack speed") {
            if !has_val || value >= 8.0 {
                85.0
            } else {
                64.0
            }
        } else if l.contains("cast speed") {
            if !has_val || value >= 14.0 {
                85.0
            } else {
                64.0
            }
        } else if is_amulet && l.contains("critical") {
            87.0
        } else if is_amulet && l.contains("spell damage") {
            if !has_val || value >= 35.0 {
                85.0
            } else {
                60.0
            }
        } else if is_belt && l.contains("strength") {
            if !has_val || value >= 30.0 {
                82.0
            } else {
                56.0
            }
        } else if is_belt && l.contains("flask") {
            if !has_val || value >= 25.0 {
                72.0
            } else {
                45.0
            }
        } else if l.contains("resistance") {
            if has_val && value < 20.0 {
                52.0
            } else if has_val && value >= 35.0 {
                86.0
            } else {
                76.0
            }
        } else if l.contains("attribute")
            || l.contains("strength")
            || l.contains("dexterity")
            || l.contains("intelligence")
        {
            if is_amulet && (!has_val || value >= 45.0) {
                86.0
            } else if has_val && value < 20.0 {
                40.0
            } else {
                70.0
            }
        } else if l.contains("stun threshold") {
            60.0
        } else if l.contains("adds ") {
            72.0
        } else {
            20.0
        }
    } else if slot.contains("glove") {
        if l.contains("attack speed") {
            if !has_val || value >= 10.0 {
                91.0
            } else {
                80.0
            }
        } else if l.contains("adds ") && l.contains("physical") && l.contains("attack") {
            if !has_val || value >= 8.0 {
                91.0
            } else {
                55.0
            }
        } else if l.contains("adds ") {
            if !has_val || value >= 12.0 {
                86.0
            } else {
                50.0
            }
        } else if l.contains("critical") {
            87.0
        } else if l.contains("rarity of items found") {
            if has_val && value < 14.0 {
                50.0
            } else if has_val && value >= 22.0 {
                93.0
            } else {
                84.0
            }
        } else if l.contains("maximum life") {
            if has_val && value < 60.0 {
                52.0
            } else if has_val && value >= 100.0 {
                92.0
            } else {
                82.0
            }
        } else if l.contains("resistance") {
            82.0
        } else if l.contains("energy shield") {
            80.0
        } else {
            20.0
        }
    } else if slot.contains("jewel") {
        if l.contains("increased maximum energy shield") {
            92.0
        } else if l.contains("critical") {
            90.0
        } else if l.contains("attack speed") || l.contains("cast speed") {
            88.0
        } else if l.contains("rage on hit")
            || (l.contains("recover") && l.contains("on kill"))
            || l.contains("penetration")
            || l.contains("exposure")
            || l.contains("chance to block")
            || (l.contains("increased ") && l.contains("damage"))
        {
            86.0
        } else if l.contains("maximum life") {
            84.0
        } else {
            20.0
        }
    } else if slot.contains("flask") || slot.contains("charm") {
        if l.contains("recovery applied instantly") || l.contains("instant recovery") {
            96.0
        } else if l.contains("charges per second") {
            94.0
        } else if l.contains("increased amount recovered") {
            if has_val && value >= 60.0 {
                90.0
            } else if has_val && value >= 40.0 {
                82.0
            } else {
                58.0
            }
        } else if l.contains("reduced charges per use")
            || l.contains("increased charges")
            || l.contains("charges gained")
        {
            88.0
        } else if l.contains("duration") {
            84.0
        } else if l.contains("increased recovery rate") {
            80.0
        } else if l.contains("guard") || l.contains("immunity") || l.contains("removes") {
            78.0
        } else {
            35.0
        }
    } else {
        // Helmets, Body Armours, Shields, Foci.
        if l.contains("total elemental resistance") || l.contains("resistance") {
            86.0
        } else if l.contains("rarity of items found") {
            if has_val && value < 14.0 {
                50.0
            } else if has_val && value >= 22.0 {
                93.0
            } else {
                84.0
            }
        } else if l.contains("maximum life") {
            if has_val && value < 60.0 {
                52.0
            } else if has_val && value >= 100.0 {
                92.0
            } else {
                82.0
            }
        } else if l.contains("energy shield") || l.contains("evasion") || l.contains("armour") {
            76.0
        } else if stat_id.starts_with("pseudo.pseudo_total_elemental_resistance")
            || stat_id.starts_with("pseudo.pseudo_total_resistance")
        {
            84.0
        } else if l.contains("movement speed") {
            92.0
        } else if l.contains("critical") || l.contains("attack speed") || l.contains("cast speed") {
            72.0
        } else if l.contains("adds ")
            || l.contains("increased physical")
            || l.contains("spell damage")
        {
            70.0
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
    };

    // Tier adjustment (EE2-inspired: T1-T2 strongly favored, T4-T6+ penalized).
    if let Some(t) = tier {
        match t {
            1 => score += 14.0,
            2 => score += 8.0,
            3 => score += 2.0,
            4 => score -= 4.0,
            5 => score -= 12.0,
            _ => score -= 24.0,
        }
    }

    // Catalyst synergy boost (e.g. Physical catalyst on a flat-phys ring signals buyer intent).
    if let Some(cat) = catalyst_type {
        if catalyst_matches_mod(cat, label) {
            score += 12.0;
        }
    }

    score.max(0.0)
}

/// Live meta modifier adjustments combining poe.ninja ladder ascendancy shares
/// and empirical Trade2 log-price Ridge weights from local observations.
#[derive(Debug, Clone, Default)]
pub struct MetaWeightContext {
    /// Archetype/stat tag bonuses derived from poe.ninja ladder ascendancy shares, bounded in [-4.0, +12.0].
    pub tag_bonuses: HashMap<&'static str, f64>,
    /// Empirical Trade2 log-price Ridge weight boosts per stat_id for this item's class, bounded in [-8.0, +14.0].
    pub stat_price_lift: HashMap<String, f64>,
    pub equipped_stat_bonus: HashMap<String, f64>,
    pub equipped_sample_count: usize,
}

impl MetaWeightContext {
    pub fn from_sources(
        build_meta: Option<&BuildMetaSnapshot>,
        class_trend: Option<&ClassTrend>,
    ) -> Self {
        let mut tag_bonuses = HashMap::new();
        if let Some(meta) =
            build_meta.filter(|m| m.total_characters >= 100 && !m.ascendancy_shares.is_empty())
        {
            const GROUPS: &[(&str, f64, &[&str])] = &[
                (
                    "melee",
                    25.0,
                    &[
                        "master at arms",
                        "titan",
                        "warbringer",
                        "smith of kitava",
                        "knight",
                        "invoker",
                        "acolyte of chayula",
                        "amazon",
                        "ritualist",
                    ],
                ),
                (
                    "bow_proj",
                    15.0,
                    &[
                        "deadeye",
                        "pathfinder",
                        "tactician",
                        "witchhunter",
                        "gemling legionnaire",
                    ],
                ),
                (
                    "caster",
                    15.0,
                    &[
                        "stormweaver",
                        "chronomancer",
                        "blood mage",
                        "lich",
                        "infernalist",
                        "oracle",
                    ],
                ),
                ("minion", 10.0, &["infernalist", "lich", "tactician"]),
                (
                    "chaos",
                    15.0,
                    &[
                        "acolyte of chayula",
                        "lich",
                        "assassin",
                        "infiltrator",
                        "pathfinder",
                    ],
                ),
                (
                    "crit",
                    15.0,
                    &[
                        "deadeye",
                        "invoker",
                        "assassin",
                        "infiltrator",
                        "amazon",
                        "blood mage",
                    ],
                ),
                (
                    "es",
                    25.0,
                    &[
                        "stormweaver",
                        "chronomancer",
                        "lich",
                        "infernalist",
                        "acolyte of chayula",
                        "invoker",
                        "infiltrator",
                    ],
                ),
                (
                    "evasion",
                    25.0,
                    &[
                        "deadeye",
                        "pathfinder",
                        "amazon",
                        "acolyte of chayula",
                        "infiltrator",
                        "assassin",
                        "invoker",
                    ],
                ),
                (
                    "armour",
                    25.0,
                    &[
                        "master at arms",
                        "titan",
                        "warbringer",
                        "smith of kitava",
                        "knight",
                    ],
                ),
                (
                    "attributes",
                    10.0,
                    &["gemling legionnaire", "ritualist", "invoker"],
                ),
                (
                    "spirit",
                    10.0,
                    &["infernalist", "invoker", "lich", "tactician"],
                ),
            ];
            for &(tag, baseline, classes) in GROUPS {
                let share: f64 = classes
                    .iter()
                    .filter_map(|c| meta.ascendancy_shares.get(*c))
                    .sum();
                let bonus = ((share - baseline) * 0.25).clamp(-4.0, 12.0);
                tag_bonuses.insert(tag, bonus);
            }
        }

        let mut stat_price_lift = HashMap::new();
        if let Some(ct) = class_trend.filter(|c| c.sample_count >= 25) {
            for (stat_id, &w) in &ct.feature_weights {
                if !stat_id.starts_with("__") && w.is_finite() {
                    stat_price_lift.insert(stat_id.clone(), (w * 15.0).clamp(-8.0, 14.0));
                }
            }
        }

        Self {
            tag_bonuses,
            stat_price_lift,
            ..Self::default()
        }
    }

    pub fn mod_bonus(&self, item_class: &str, label: &str, stat_id: &str) -> f64 {
        let l = label.to_ascii_lowercase();
        let slot = item_class.to_ascii_lowercase();
        let mut sum = 0.0;
        let mut n = 0usize;
        let mut add_tag = |tag: &str| {
            if let Some(&b) = self.tag_bonuses.get(tag) {
                sum += b;
                n += 1;
            }
        };

        if l.contains("melee")
            || l.contains("attack speed")
            || (l.contains("attack") && (l.contains("adds ") || l.contains("damage")))
            || l.contains("physical damage")
        {
            add_tag("melee");
        }
        if l.contains("bow")
            || l.contains("projectile")
            || l.contains("arrow")
            || slot.contains("bow")
            || slot.contains("quiver")
        {
            add_tag("bow_proj");
        }
        if l.contains("spell") || l.contains("cast speed") || l.contains("mana regeneration") {
            add_tag("caster");
        }
        if l.contains("minion") || l.contains("ally") || l.contains("allies") {
            add_tag("minion");
        }
        if l.contains("chaos") {
            add_tag("chaos");
        }
        if l.contains("critical") || l.contains("crit ") {
            add_tag("crit");
        }
        if l.contains("energy shield") {
            add_tag("es");
        }
        if l.contains("evasion") {
            add_tag("evasion");
        }
        if l.contains("armour") {
            add_tag("armour");
        }
        if l.contains("attribute")
            || l.contains("strength")
            || l.contains("dexterity")
            || l.contains("intelligence")
        {
            add_tag("attributes");
        }
        if l.contains("spirit") {
            add_tag("spirit");
        }

        let ladder_bonus = if n > 0 {
            (sum / n as f64).clamp(-4.0, 12.0)
        } else {
            0.0
        };
        let emp_bonus = self.stat_price_lift.get(stat_id).copied().unwrap_or(0.0);
        let equipped = self
            .equipped_stat_bonus
            .get(stat_id)
            .copied()
            .unwrap_or(0.0);
        (ladder_bonus + emp_bonus + equipped).clamp(-10.0, 18.0)
    }
}

/// Slot/value/tier/catalyst scorer adjusted by live poe.ninja ladder meta and empirical price lift.
/// Junk/filler mods (`base <= 25.0`) are never boosted into auto-selection.
pub fn slot_mod_weight_with_meta(
    item_class: &str,
    label: &str,
    stat_id: &str,
    value: f64,
    tier: Option<u8>,
    catalyst_type: Option<&str>,
    meta: Option<&MetaWeightContext>,
) -> f64 {
    let base = slot_mod_weight_scored(item_class, label, stat_id, value, tier, catalyst_type);
    if base <= 25.0 {
        return base;
    }
    match meta {
        Some(m) => (base + m.mod_bonus(item_class, label, stat_id)).clamp(0.0, 115.0),
        None => base,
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
                && m.values
                    .first()
                    .zip(m.ranges.first())
                    .is_some_and(|(&v, &(lo, hi))| hi > lo && (v - lo) / (hi - lo) >= 0.80)
        });
        let score = if has_top_roll || item.sockets >= 2 {
            80
        } else {
            58
        };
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
    if item.mods.iter().any(|m| {
        m.text.to_ascii_lowercase().contains("charm slot")
            && m.values.first().copied().unwrap_or(0.0) >= 2.0
    }) {
        score += 18.0;
        reasons.push("2+ charm slots");
    }
    if let Some(ref wp) = item.weapon_props {
        if let Some(q_dps) = wp.q20_dps(item.quality, item.is_unmodifiable()) {
            if q_dps >= 450.0 {
                score += 22.0;
                reasons.push("high Q20 DPS");
            } else if q_dps >= 280.0 {
                score += 10.0;
            }
        }
    }
    if let Some(ref ap) = item.armour_props {
        let es = ap
            .q20_es(item.quality, item.is_unmodifiable())
            .unwrap_or(0.0);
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

/// Strictly conservative guard: returns true ONLY when a rare is unmistakably vendor-tier
/// with zero T1/T2 mods, zero chase mods, no fracture/corruption/extra sockets, and low ML estimate.
pub fn is_safe_auto_skip_trash(
    item: &ParsedItem,
    triage: &TriageReport,
    instant_list_ex: f64,
) -> bool {
    if triage.route != ItemRoute::WearableRare
        || triage.badge != TriageBadge::Trash
        || triage.score > 32
    {
        return false;
    }
    if item.is_fractured || item.sanctified || item.corrupted || has_exceptional_sockets(item) {
        return false;
    }
    if instant_list_ex >= 15.0 {
        return false;
    }
    let c = item.item_class.to_ascii_lowercase();
    for special in [
        "jewel", "tablet", "waystone", "map", "relic", "flask", "charm", "tincture",
    ] {
        if c.contains(special) {
            return false;
        }
    }
    if item.mods.iter().any(|m| m.tier.is_some_and(|t| t <= 2)) {
        return false;
    }
    for m in &item.mods {
        let low = m.text.to_ascii_lowercase();
        if low.contains("to level of ")
            || low.contains("spirit")
            || low.contains("charm slot")
            || low.contains("critical")
        {
            return false;
        }
        if low.contains("movement speed") && m.values.first().copied().unwrap_or(0.0) >= 20.0 {
            return false;
        }
        if low.contains("rarity of items found") && m.values.first().copied().unwrap_or(0.0) >= 20.0
        {
            return false;
        }
    }
    true
}

/// Strictly conservative guard: returns true ONLY for cheap, uncorrupted, average-roll Uniques
/// that already have a `poe.ninja` floor (expensive / top-roll / 2-socket Uniques always live-check).
pub fn is_safe_auto_skip_unique(
    item: &ParsedItem,
    ninja_floor_ex: f64,
    divine_in_ex: Option<f64>,
) -> bool {
    if item.rarity != Rarity::Unique || item.corrupted || item.sanctified {
        return false;
    }
    if has_exceptional_sockets(item) || item.sockets >= 2 {
        return false;
    }
    let ceiling = divine_in_ex.map(|d| (d * 0.5).min(100.0)).unwrap_or(100.0);
    if !(ninja_floor_ex > 0.0 && ninja_floor_ex < ceiling) {
        return false;
    }
    let has_high_roll = item.mods.iter().any(|m| {
        !m.ranges.is_empty()
            && m.values
                .first()
                .zip(m.ranges.first())
                .is_some_and(|(&v, &(lo, hi))| hi > lo && (v - lo) / (hi - lo) >= 0.75)
    });
    !has_high_roll
}
