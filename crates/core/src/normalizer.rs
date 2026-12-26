use crate::item::{ModKind, ParsedItem};
use crate::ninja::NinjaPrices;
use crate::trade::Listing;
use serde::{Deserialize, Serialize};

/// Known PoE2 Rune / Soul Core entry used to strip socketed stat bonuses and value sockets.
#[derive(Debug, Clone, Copy)]
pub struct SocketableSpec {
    pub name: &'static str,
    pub weapon_pattern: &'static str,
    pub weapon_val: f64,
    pub armour_pattern: &'static str,
    pub armour_val: f64,
    pub local_phys_pct: f64,
    pub local_def_pct: f64,
}

pub const SOCKETABLE_TABLE: &[SocketableSpec] = &[
    // Common PoE2 Runes
    SocketableSpec {
        name: "Iron Rune",
        weapon_pattern: "increased physical damage",
        weapon_val: 20.0,
        armour_pattern: "increased armour, evasion and energy shield",
        armour_val: 20.0,
        local_phys_pct: 20.0,
        local_def_pct: 20.0,
    },
    SocketableSpec {
        name: "Greater Iron Rune",
        weapon_pattern: "increased physical damage",
        weapon_val: 25.0,
        armour_pattern: "increased armour, evasion and energy shield",
        armour_val: 25.0,
        local_phys_pct: 25.0,
        local_def_pct: 25.0,
    },
    SocketableSpec {
        name: "Desert Rune",
        weapon_pattern: "fire damage",
        weapon_val: 10.0,
        armour_pattern: "to fire resistance",
        armour_val: 12.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Glacial Rune",
        weapon_pattern: "cold damage",
        weapon_val: 8.5,
        armour_pattern: "to cold resistance",
        armour_val: 12.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Storm Rune",
        weapon_pattern: "lightning damage",
        weapon_val: 10.5,
        armour_pattern: "to lightning resistance",
        armour_val: 12.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Body Rune",
        weapon_pattern: "life per enemy killed",
        weapon_val: 10.0,
        armour_pattern: "to maximum life",
        armour_val: 25.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Mind Rune",
        weapon_pattern: "mana per enemy killed",
        weapon_val: 8.0,
        armour_pattern: "to maximum mana",
        armour_val: 25.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Rebirth Rune",
        weapon_pattern: "life per enemy hit",
        weapon_val: 6.0,
        armour_pattern: "life regeneration per second",
        armour_val: 8.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Inspiration Rune",
        weapon_pattern: "reduced mana cost",
        weapon_val: 4.0,
        armour_pattern: "increased mana regeneration rate",
        armour_val: 15.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Stone Rune",
        weapon_pattern: "stun buildup",
        weapon_val: 25.0,
        armour_pattern: "to stun threshold",
        armour_val: 40.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Vision Rune",
        weapon_pattern: "accuracy rating",
        weapon_val: 80.0,
        armour_pattern: "life and mana recovery",
        armour_val: 10.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    // PoE2 Soul Cores
    SocketableSpec {
        name: "Soul Core of Tacati",
        weapon_pattern: "chance to poison",
        weapon_val: 15.0,
        armour_pattern: "to chaos resistance",
        armour_val: 7.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Opiloti",
        weapon_pattern: "chance to inflict bleeding",
        weapon_val: 15.0,
        armour_pattern: "charm charges gained",
        armour_val: 10.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Jiquani",
        weapon_pattern: "recover",
        weapon_val: 2.0,
        armour_pattern: "increased maximum life",
        armour_val: 2.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Zalatl",
        weapon_pattern: "recover",
        weapon_val: 2.0,
        armour_pattern: "increased maximum mana",
        armour_val: 2.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Citaqualotl",
        weapon_pattern: "elemental damage with attacks",
        weapon_val: 30.0,
        armour_pattern: "to all elemental resistances",
        armour_val: 5.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Puhuarte",
        weapon_pattern: "chance to ignite",
        weapon_val: 30.0,
        armour_pattern: "to maximum fire resistance",
        armour_val: 1.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Tzamoto",
        weapon_pattern: "freeze buildup",
        weapon_val: 20.0,
        armour_pattern: "to maximum cold resistance",
        armour_val: 1.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Xopec",
        weapon_pattern: "chance to shock",
        weapon_val: 30.0,
        armour_pattern: "to maximum lightning resistance",
        armour_val: 1.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Azcapa",
        weapon_pattern: "to spirit",
        weapon_val: 15.0,
        armour_pattern: "rarity of items found",
        armour_val: 10.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Topotante",
        weapon_pattern: "penetrates",
        weapon_val: 15.0,
        armour_pattern: "elemental ailment threshold",
        armour_val: 15.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Quipolatl",
        weapon_pattern: "increased attack speed",
        weapon_val: 5.0,
        armour_pattern: "slowing potency",
        armour_val: 10.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Ticaba",
        weapon_pattern: "critical damage bonus",
        weapon_val: 12.0,
        armour_pattern: "reduced extra damage from critical",
        armour_val: 10.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Atmohua",
        weapon_pattern: "convert",
        weapon_val: 20.0,
        armour_pattern: "increased energy shield",
        armour_val: 15.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Cholotl",
        weapon_pattern: "projectile speed",
        weapon_val: 20.0,
        armour_pattern: "to stun threshold",
        armour_val: 30.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
    SocketableSpec {
        name: "Soul Core of Zantipi",
        weapon_pattern: "intelligence",
        weapon_val: 10.0,
        armour_pattern: "to all attributes",
        armour_val: 5.0,
        local_phys_pct: 0.0,
        local_def_pct: 0.0,
    },
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NormalizedItemSummary {
    pub socketed_names: Vec<String>,
    pub socketable_value_ex: f64,
    pub q20_pdps: Option<f64>,
    pub q20_edps: Option<f64>,
    pub q20_dps: Option<f64>,
    pub q20_ar: Option<f64>,
    pub q20_ev: Option<f64>,
    pub q20_es: Option<f64>,
    pub stripped_local_phys_pct: f64,
    pub stripped_local_def_pct: f64,
}

pub fn lookup_socketable(name: &str) -> Option<&'static SocketableSpec> {
    let low = name.trim().to_ascii_lowercase();
    SOCKETABLE_TABLE
        .iter()
        .find(|s| s.name.to_ascii_lowercase() == low)
}

fn infer_socketables_from_rune_mod(
    text: &str,
    value: f64,
    is_weapon: bool,
) -> Vec<&'static SocketableSpec> {
    let low = text.to_ascii_lowercase();
    let spec = SOCKETABLE_TABLE.iter().find(|s| {
        let pat = if is_weapon {
            s.weapon_pattern
        } else {
            s.armour_pattern
        };
        low.contains(pat)
    });
    let Some(spec) = spec else {
        return Vec::new();
    };
    let unit = if is_weapon {
        spec.weapon_val
    } else {
        spec.armour_val
    };
    let count = if unit > 0.0 && value > 0.0 {
        (value / unit).round().clamp(1.0, 4.0) as usize
    } else {
        1
    };
    vec![spec; count]
}

/// Normalizes a user's parsed item by stripping socketed Rune/Soul Core bonuses and
/// recalculating uncorrupted weapon/armour stats to a standardized 20% quality baseline.
pub fn normalize_user_item(item: &ParsedItem, ninja: &NinjaPrices) -> NormalizedItemSummary {
    let is_weapon = item.is_weapon_class();
    let unmodifiable = item.is_unmodifiable();
    let mut socketed_names = Vec::new();
    let mut socketable_value_ex = 0.0;
    let mut stripped_local_phys_pct = 0.0;
    let mut stripped_local_def_pct = 0.0;

    for m in &item.mods {
        if m.kind != ModKind::Rune {
            continue;
        }
        let val = m.values.first().copied().unwrap_or(0.0);
        let low = m.text.to_ascii_lowercase();
        for spec in infer_socketables_from_rune_mod(&m.text, val, is_weapon) {
            socketed_names.push(spec.name.to_string());
            if let Some(p) = ninja.lookup(spec.name) {
                socketable_value_ex += p;
            }
        }
        // Use the actual parsed rune percentage instead of stale 0.1.0 table constants.
        if val > 0.0 {
            if is_weapon && low.contains("increased physical damage") {
                stripped_local_phys_pct += val;
            } else if !is_weapon
                && low.contains("increased ")
                && (low.contains("armour")
                    || low.contains("evasion")
                    || low.contains("energy shield"))
            {
                stripped_local_def_pct += val;
            }
        }
    }

    // Also include explicit `% increased Physical Damage` backing-out when Iron Runes are socketed.
    let existing_local_phys_pct: f64 = item
        .mods
        .iter()
        .filter(|m| {
            m.kind != ModKind::Rune
                && m.text
                    .to_ascii_lowercase()
                    .contains("increased physical damage")
        })
        .filter_map(|m| m.values.first().copied())
        .sum();
    let mut existing_ar_pct = 0.0;
    let mut existing_ev_pct = 0.0;
    let mut existing_es_pct = 0.0;
    for m in &item.mods {
        if m.kind == ModKind::Rune {
            continue;
        }
        let l = m.text.to_ascii_lowercase();
        let v = m.values.first().copied().unwrap_or(0.0);
        if l.contains("increased ") {
            if l.contains("armour") {
                existing_ar_pct += v;
            }
            if l.contains("evasion") {
                existing_ev_pct += v;
            }
            if l.contains("energy shield") {
                existing_es_pct += v;
            }
        }
    }

    let (q20_pdps, q20_edps, q20_dps) = if let Some(ref wp) = item.weapon_props {
        let mut pdps = wp.q20_pdps(item.quality, unmodifiable);
        if let Some(ref mut p) = pdps {
            if stripped_local_phys_pct > 0.0 {
                let base_mult = 1.0 + existing_local_phys_pct / 100.0;
                let with_rune_mult = base_mult + stripped_local_phys_pct / 100.0;
                *p *= base_mult / with_rune_mult;
            }
        }
        let edps = wp.edps();
        let dps = wp.q20_dps(item.quality, unmodifiable).map(|d| {
            if let (Some(raw_p), Some(adj_p)) = (wp.q20_pdps(item.quality, unmodifiable), pdps) {
                (d - raw_p + adj_p).max(0.0)
            } else {
                d
            }
        });
        (pdps, edps, dps)
    } else {
        (None, None, None)
    };

    let def_strip = |raw: Option<f64>, existing_pct: f64| {
        raw.map(|v| {
            if stripped_local_def_pct > 0.0 {
                let base_mult = 1.0 + existing_pct / 100.0;
                let with_rune_mult = base_mult + stripped_local_def_pct / 100.0;
                v * (base_mult / with_rune_mult)
            } else {
                v
            }
        })
    };

    let (q20_ar, q20_ev, q20_es) = if let Some(ref ap) = item.armour_props {
        (
            def_strip(ap.q20_ar(item.quality, unmodifiable), existing_ar_pct),
            def_strip(ap.q20_ev(item.quality, unmodifiable), existing_ev_pct),
            def_strip(ap.q20_es(item.quality, unmodifiable), existing_es_pct),
        )
    } else {
        (None, None, None)
    };

    NormalizedItemSummary {
        socketed_names,
        socketable_value_ex,
        q20_pdps,
        q20_edps,
        q20_dps,
        q20_ar,
        q20_ev,
        q20_es,
        stripped_local_phys_pct,
        stripped_local_def_pct,
    }
}

/// Computes informational `listing.socketable_value_ex` without mutating `adjusted_price_ex`.
/// In PoE 2, extracting augments costs an Orb of Extraction and overwriting destroys them.
pub fn normalize_listing_price(listing: &mut Listing, ninja: &NinjaPrices) {
    let mut sock_val = 0.0;
    if !listing.item_summary.socketed_items.is_empty() {
        for name in &listing.item_summary.socketed_items {
            if let Some(p) = ninja.lookup(name) {
                sock_val += p;
            }
        }
    } else if !listing.item_summary.rune_mods.is_empty() {
        let is_weapon = listing.item_summary.dps.is_some();
        for rm in &listing.item_summary.rune_mods {
            let val = rm
                .split(|c: char| !c.is_ascii_digit() && c != '.')
                .find_map(|tok| tok.parse::<f64>().ok())
                .unwrap_or(0.0);
            for spec in infer_socketables_from_rune_mod(rm, val, is_weapon) {
                if let Some(p) = ninja.lookup(spec.name) {
                    sock_val += p;
                }
            }
        }
    }
    listing.socketable_value_ex = sock_val;
    listing.adjusted_price_ex = listing.price_ex;
}
