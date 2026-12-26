use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Rarity {
    Normal,
    Magic,
    Rare,
    Unique,
    Currency,
    Gem,
    Other,
}

impl Rarity {
    pub fn as_trade_option(self) -> Option<&'static str> {
        match self {
            Rarity::Normal => Some("normal"),
            Rarity::Magic => Some("magic"),
            Rarity::Rare => Some("rare"),
            Rarity::Unique => Some("unique"),
            _ => None,
        }
    }

    pub fn is_gear(self) -> bool {
        matches!(self, Rarity::Normal | Rarity::Magic | Rarity::Rare)
    }

    pub fn is_stackable_or_currency(self) -> bool {
        matches!(self, Rarity::Currency | Rarity::Gem)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModKind {
    Implicit,
    Explicit,
    Fractured,
    Desecrated,
    Rune,
    Enchant,
    Crafted,
    Unique,
}

impl ModKind {
    pub fn stat_type_prefix(self) -> &'static str {
        match self {
            ModKind::Implicit => "implicit",
            ModKind::Explicit => "explicit",
            ModKind::Fractured => "fractured",
            ModKind::Desecrated => "desecrated",
            ModKind::Rune => "augment",
            ModKind::Enchant => "enchant",
            ModKind::Crafted => "crafted",
            ModKind::Unique => "explicit",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ModKind::Implicit => "implicit",
            ModKind::Explicit => "explicit",
            ModKind::Fractured => "fractured",
            ModKind::Desecrated => "desecrated",
            ModKind::Rune => "rune",
            ModKind::Enchant => "enchant",
            ModKind::Crafted => "crafted",
            ModKind::Unique => "unique",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AffixType {
    Prefix,
    Suffix,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemMod {
    pub text: String,
    pub values: Vec<f64>,
    pub kind: ModKind,
    pub affix: Option<AffixType>,
    pub tier: Option<u8>,
    pub mod_name: Option<String>,
    pub ranges: Vec<(f64, f64)>,
}

impl ItemMod {
    /// Returns compact prefix/suffix tier label like `"P1"`, `"S2"`, `"P"`, `"S"`, or `"T1"`.
    pub fn affix_tier_tag(&self) -> Option<String> {
        match (self.affix, self.tier) {
            (Some(AffixType::Prefix), Some(t)) => Some(format!("P{}", t)),
            (Some(AffixType::Suffix), Some(t)) => Some(format!("S{}", t)),
            (Some(AffixType::Prefix), None) => Some("P".to_string()),
            (Some(AffixType::Suffix), None) => Some("S".to_string()),
            (None, Some(t)) => Some(format!("T{}", t)),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Requirements {
    pub level: Option<u32>,
    pub str_req: Option<u32>,
    pub dex_req: Option<u32>,
    pub int_req: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WeaponProps {
    pub phys_min: Option<f64>,
    pub phys_max: Option<f64>,
    pub ele_ranges: Vec<(f64, f64)>,
    pub chaos_range: Option<(f64, f64)>,
    pub aps: Option<f64>,
    pub crit_chance: Option<f64>,
}

impl WeaponProps {
    pub fn has_any(&self) -> bool {
        self.phys_min.is_some()
            || !self.ele_ranges.is_empty()
            || self.chaos_range.is_some()
            || self.aps.is_some()
    }

    pub fn pdps(&self) -> Option<f64> {
        let avg = (self.phys_min? + self.phys_max?) / 2.0;
        let aps = self.aps?;
        Some(avg * aps)
    }

    pub fn edps(&self) -> Option<f64> {
        if self.ele_ranges.is_empty() {
            return None;
        }
        let aps = self.aps?;
        let avg_sum: f64 = self.ele_ranges.iter().map(|(lo, hi)| (lo + hi) / 2.0).sum();
        Some(avg_sum * aps)
    }

    pub fn dps(&self) -> Option<f64> {
        let aps = self.aps?;
        let mut avg = 0.0;
        let mut any = false;
        if let (Some(lo), Some(hi)) = (self.phys_min, self.phys_max) {
            avg += (lo + hi) / 2.0;
            any = true;
        }
        for (lo, hi) in &self.ele_ranges {
            avg += (lo + hi) / 2.0;
            any = true;
        }
        if let Some((lo, hi)) = self.chaos_range {
            avg += (lo + hi) / 2.0;
            any = true;
        }
        if any {
            Some(avg * aps)
        } else {
            None
        }
    }

    pub fn cdps(&self) -> Option<f64> {
        let (lo, hi) = self.chaos_range?;
        let aps = self.aps?;
        Some(((lo + hi) / 2.0) * aps)
    }

    /// Physical DPS normalized to 20% quality when modifiable (matching EE2 calc-q20).
    pub fn q20_pdps(&self, quality: Option<u32>, unmodifiable: bool) -> Option<f64> {
        let pdps = self.pdps()?;
        if unmodifiable {
            return Some(pdps);
        }
        let q = quality.unwrap_or(0) as f64;
        if q >= 20.0 {
            Some(pdps)
        } else {
            Some(pdps * (1.20 / (1.0 + q / 100.0)))
        }
    }

    /// Total DPS normalized to 20% quality (only scales physical component).
    pub fn q20_dps(&self, quality: Option<u32>, unmodifiable: bool) -> Option<f64> {
        let dps = self.dps()?;
        if unmodifiable {
            return Some(dps);
        }
        let pdps = self.pdps().unwrap_or(0.0);
        let q20_pdps = self.q20_pdps(quality, unmodifiable).unwrap_or(pdps);
        Some(dps - pdps + q20_pdps)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmourProps {
    pub armour: Option<f64>,
    pub evasion: Option<f64>,
    pub energy_shield: Option<f64>,
    pub block: Option<f64>,
}

impl ArmourProps {
    pub fn has_any(&self) -> bool {
        self.armour.is_some()
            || self.evasion.is_some()
            || self.energy_shield.is_some()
            || self.block.is_some()
    }

    pub fn q20_ar(&self, quality: Option<u32>, unmodifiable: bool) -> Option<f64> {
        scale_q20(self.armour?, quality, unmodifiable)
    }

    pub fn q20_ev(&self, quality: Option<u32>, unmodifiable: bool) -> Option<f64> {
        scale_q20(self.evasion?, quality, unmodifiable)
    }

    pub fn q20_es(&self, quality: Option<u32>, unmodifiable: bool) -> Option<f64> {
        scale_q20(self.energy_shield?, quality, unmodifiable)
    }
}

fn scale_q20(val: f64, quality: Option<u32>, unmodifiable: bool) -> Option<f64> {
    if unmodifiable {
        return Some(val);
    }
    let q = quality.unwrap_or(0) as f64;
    if q >= 20.0 {
        Some(val)
    } else {
        Some(val * (1.20 / (1.0 + q / 100.0)))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedItem {
    pub item_class: String,
    pub rarity: Rarity,
    pub name: Option<String>,
    pub base_type: String,
    pub ilvl: Option<u32>,
    pub quality: Option<u32>,
    #[serde(default)]
    pub catalyst_type: Option<String>,
    pub sockets: u32,
    pub corrupted: bool,
    #[serde(default)]
    pub twice_corrupted: bool,
    pub unidentified: bool,
    #[serde(default)]
    pub unidentified_tier: Option<u8>,
    pub mirrored: bool,
    #[serde(default)]
    pub sanctified: bool,
    #[serde(default)]
    pub is_fractured: bool,
    #[serde(default)]
    pub open_prefixes: u8,
    #[serde(default)]
    pub open_suffixes: u8,
    pub stack_size: Option<(u32, u32)>,
    pub gem_level: Option<u32>,
    #[serde(default)]
    pub spirit: Option<f64>,
    #[serde(default)]
    pub map_tier: Option<u32>,
    #[serde(default)]
    pub area_level: Option<u32>,
    #[serde(default)]
    pub map_iir: Option<u32>,
    #[serde(default)]
    pub map_packsize: Option<u32>,
    pub requirements: Requirements,
    pub weapon_props: Option<WeaponProps>,
    pub armour_props: Option<ArmourProps>,
    pub mods: Vec<ItemMod>,
    pub raw_text: String,
}

impl ParsedItem {
    pub fn display_name(&self) -> String {
        match &self.name {
            Some(n) if !n.is_empty() && n != &self.base_type => {
                if !self.base_type.is_empty()
                    && n.to_ascii_lowercase()
                        .contains(&self.base_type.to_ascii_lowercase())
                {
                    n.clone()
                } else {
                    format!("{} — {}", n, self.base_type)
                }
            }
            _ => self.base_type.clone(),
        }
    }

    pub fn is_weapon_class(&self) -> bool {
        let c = self.item_class.to_ascii_lowercase();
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
    }

    pub fn is_unmodifiable(&self) -> bool {
        self.corrupted || self.mirrored || self.sanctified
    }

    pub fn q20_spirit(&self) -> Option<f64> {
        scale_q20(self.spirit?, self.quality, self.is_unmodifiable())
    }

    pub fn is_armour_class(&self) -> bool {
        let c = self.item_class.to_ascii_lowercase();
        c.contains("helmet")
            || c.contains("body armour")
            || c.contains("gloves")
            || c.contains("boots")
            || c.contains("shield")
            || c.contains("buckler")
            || c.contains("targe")
            || c.contains("focus")
            || c.contains("foci")
    }

    pub fn is_ninja_candidate(&self) -> bool {
        if matches!(self.rarity, Rarity::Currency | Rarity::Gem) {
            return true;
        }
        let c = self.item_class.to_ascii_lowercase();
        c.contains("currency")
            || c.contains("rune")
            || c.contains("soul core")
            || c.contains("idol")
            || c.contains("omen")
            || c.contains("essence")
            || c.contains("catalyst")
            || c.contains("distilled")
            || c.contains("liquid")
            || c.contains("fragment")
            || c.contains("splinter")
            || c.contains("uncut")
            || c.contains("gem")
            || c.contains("socketable")
            || c.contains("augment")
            || c.contains("forgemark")
            || c.contains("bloodmark")
            || c.contains("verisium")
            || c.contains("lineage")
            || c.contains("expedition")
            || (c.contains("waystone") && self.rarity == Rarity::Normal)
            || (c.contains("tablet") && self.rarity == Rarity::Normal)
    }

    pub fn stack_count(&self) -> u32 {
        self.stack_size.map(|(n, _)| n.max(1)).unwrap_or(1)
    }
}
