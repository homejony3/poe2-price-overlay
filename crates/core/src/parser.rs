use crate::item::{
    AffixType, ArmourProps, ItemMod, ModKind, ParsedItem, Rarity, Requirements, WeaponProps,
};
use once_cell::sync::Lazy;
use regex::Regex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("Empty item text")]
    Empty,
    #[error("Text does not look like a Path of Exile item")]
    NotAnItem,
}

static RE_MARKUP_PIPE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[[^\]|]+\|([^\]]+)\]").unwrap());
static RE_MARKUP_SIMPLE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[([^\]]+)\]").unwrap());
static RE_INLINE_RANGE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"([+-]?\d+(?:\.\d+)?)\((-?\d+(?:\.\d+)?)-(-?\d+(?:\.\d+)?)\)").unwrap()
});
static RE_NUMBER: Lazy<Regex> = Lazy::new(|| Regex::new(r"([+-]?\d+(?:\.\d+)?)").unwrap());
static RE_RANGE_PAIR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(\d+(?:\.\d+)?)\s*-\s*(\d+(?:\.\d+)?)").unwrap());
static RE_TIER: Lazy<Regex> = Lazy::new(|| Regex::new(r"\(Tier:\s*(\d+)\)").unwrap());
static RE_MOD_NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r#""([^"]+)""#).unwrap());
static RE_SUFFIX_TAG: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\s*\((implicit|rune|augmented|enchant|desecrated|fractured|crafted|mutated|scourge)\)\s*$")
        .unwrap()
});
static RE_QUALITY: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"Quality(?:\s*\(([^)]+)\))?:\s*\+?(\d+)%").unwrap());
static RE_ILVL: Lazy<Regex> = Lazy::new(|| Regex::new(r"Item Level:\s*(\d+)").unwrap());
static RE_STACK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"Stack Size:\s*([\d,\.]+)\s*/\s*([\d,\.]+)").unwrap());
static RE_LEVEL: Lazy<Regex> = Lazy::new(|| Regex::new(r"^Level:\s*(\d+)").unwrap());
static RE_MAP_TIER: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:Waystone|Map)\s+Tier:\s*(\d+)").unwrap());
static RE_UNIDENTIFIED: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^Unidentified(?:\s*\(Tier\s*(\d+)\))?$").unwrap());
static RE_WAYSTONE_TIER_BASE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)Waystone\s*\(Tier\s*(\d+)\)").unwrap());
static RE_UNCUT_GEM_BASE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^(Uncut\s+(?:Skill|Spirit|Support)\s+Gem)\s*\(Level\s*(\d+)\)$").unwrap()
});
static RE_UNSCALABLE_SUFFIX: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\s*[—–-]\s*unscalable\s+value\b|\s*\(unscalable\s+value\)|\s*\(\.\.\.\)|\s*\(\)",
    )
    .unwrap()
});

/// Strips commas placed strictly between ASCII digits (e.g. `414-1,043` -> `414-1043`).
fn strip_number_commas(s: &str) -> String {
    if !s.contains(',') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.char_indices() {
        if ch == ','
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit()
        {
            continue;
        }
        out.push(ch);
    }
    out
}

/// Strips PoE2 bracket markup like `[Physical|Physical]` or `[Hit]` and collapses whitespace.
pub fn strip_markup(s: &str) -> String {
    let pass1 = RE_MARKUP_PIPE.replace_all(s, "$1");
    let pass2 = RE_MARKUP_SIMPLE.replace_all(&pass1, "$1");
    pass2.trim().to_string()
}

/// Parses an item clipboard text (either plain Ctrl+C or advanced Ctrl+Alt+C format).
pub fn parse_item_text(raw: &str) -> Result<ParsedItem, ParseError> {
    parse_item_text_with_bases(raw, &[])
}

/// Parses item clipboard text, optionally using known base-type names to disambiguate Magic items.
pub fn parse_item_text_with_bases(
    raw: &str,
    known_bases: &[String],
) -> Result<ParsedItem, ParseError> {
    let normalized = raw
        .trim_start_matches('\u{feff}')
        .replace('\u{200b}', "")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(ParseError::Empty);
    }

    // Split on separator lines (`--------`).
    let mut sections: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for line in trimmed.lines() {
        let l = line.trim();
        if l.starts_with("----") {
            if !current.is_empty() {
                sections.push(current);
                current = Vec::new();
            }
        } else if !l.is_empty() {
            current.push(l.to_string());
        }
    }
    if !current.is_empty() {
        sections.push(current);
    }

    if sections.is_empty() {
        return Err(ParseError::Empty);
    }

    // Strip PoE 2 "You cannot use this item. Its stats will be ignored" warning header.
    if let Some(first_mut) = sections.first_mut() {
        first_mut.retain(|l| {
            !l.to_ascii_lowercase()
                .starts_with("you cannot use this item")
        });
    }
    while sections.first().is_some_and(|s| s.is_empty()) {
        sections.remove(0);
    }
    if sections.len() >= 2
        && !sections[0]
            .iter()
            .any(|l| l.starts_with("Item Class:") || l.starts_with("Rarity:"))
        && sections[1]
            .iter()
            .any(|l| l.starts_with("Item Class:") || l.starts_with("Rarity:"))
    {
        sections.remove(0);
    }
    if sections.is_empty() {
        return Err(ParseError::Empty);
    }

    let first = &sections[0];
    let has_header = first.iter().any(|l| l.starts_with("Item Class:"))
        || first.iter().any(|l| l.starts_with("Rarity:"));
    if !has_header {
        return Err(ParseError::NotAnItem);
    }

    let mut item_class = String::new();
    let mut rarity = Rarity::Other;
    let mut name_lines: Vec<String> = Vec::new();

    for line in first {
        if let Some(rest) = line.strip_prefix("Item Class:") {
            item_class = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("Rarity:") {
            rarity = parse_rarity(rest.trim());
        } else {
            name_lines.push(line.trim().to_string());
        }
    }

    let (name, base_type) = resolve_name_and_base(rarity, &name_lines, known_bases);

    let mut ilvl = None;
    let mut quality = None;
    let mut catalyst_type = None;
    let mut sockets = 0u32;
    let mut corrupted = false;
    let mut twice_corrupted = false;
    let mut unidentified = false;
    let mut unidentified_tier = None;
    let mut mirrored = false;
    let mut sanctified = false;
    let mut is_fractured = false;
    let mut stack_size = None;
    let mut gem_level = None;
    let mut spirit = None;
    let mut map_tier = None;
    let mut area_level = None;
    let mut map_iir = None;
    let mut map_packsize = None;
    let mut requirements = Requirements::default();
    let mut weapon = WeaponProps::default();
    let mut armour = ArmourProps::default();
    let mut mods: Vec<ItemMod> = Vec::new();

    let mut seen_ilvl_or_props = false;
    let mut has_advanced_headers = trimmed.contains("{ ") && trimmed.contains("Modifier");

    // Pre-scan for advanced mod headers in any section.
    if !has_advanced_headers {
        has_advanced_headers = sections
            .iter()
            .skip(1)
            .flatten()
            .any(|l| l.starts_with('{') && l.ends_with('}'));
    }

    // Walk remaining sections safely.
    for sec in sections.iter().skip(1) {
        if sec.is_empty() {
            continue;
        }

        // Skip requirements section (PoE1 "Requirements:" or PoE2 "Requires:").
        if sec[0].starts_with("Requirements:") || sec[0].starts_with("Requires:") {
            parse_requirements(sec, &mut requirements);
            seen_ilvl_or_props = true;
            continue;
        }

        // Skip obvious help/note-only sections.
        if sec.len() == 1 && is_help_or_note_line(&sec[0]) {
            continue;
        }

        let mut active_header: Option<ModHeader> = None;
        let mut pending_lines: Vec<(String, Option<ModKind>)> = Vec::new();
        let mut section_had_props = false;
        let mut section_had_mod_header = false;
        let mut section_is_flavour = false;

        let flush_pending = |hdr: &Option<ModHeader>,
                             lines: &mut Vec<(String, Option<ModKind>)>,
                             out: &mut Vec<ItemMod>| {
            if lines.is_empty() {
                return;
            }
            if let Some(h) = hdr {
                let joined_raw = lines
                    .iter()
                    .map(|(t, _)| t.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let kind = lines.iter().find_map(|(_, k)| *k).unwrap_or(h.kind);
                out.push(build_mod(
                    &joined_raw,
                    kind,
                    h.affix,
                    h.tier,
                    h.name.clone(),
                ));
            } else {
                for (t, k_opt) in lines.iter() {
                    let kind = k_opt.unwrap_or(if rarity == Rarity::Unique {
                        ModKind::Unique
                    } else {
                        ModKind::Explicit
                    });
                    out.push(build_mod(t, kind, None, None, None));
                }
            }
            lines.clear();
        };

        // Check if this section is purely flavour text (no header, no tags, looks like prose after mods/corrupted/unid).
        if has_advanced_headers {
            if is_advanced_unique_flavour_section(
                sec,
                &rarity,
                seen_ilvl_or_props,
                !mods.is_empty(),
            ) {
                continue;
            }
        } else if is_probable_flavour_section(
            sec,
            &rarity,
            corrupted,
            seen_ilvl_or_props,
            !mods.is_empty(),
        ) {
            section_is_flavour = true;
        }

        if section_is_flavour {
            continue;
        }

        let mut in_paren_block = false;
        for line in sec {
            if in_paren_block {
                if line.trim_end().ends_with(')') {
                    in_paren_block = false;
                }
                continue;
            }
            if line.starts_with('{') && line.ends_with('}') {
                flush_pending(&active_header, &mut pending_lines, &mut mods);
                active_header = parse_mod_header(line);
                section_had_mod_header = true;
                continue;
            }

            if is_help_or_note_line(line) {
                continue;
            }

            if let Some(cap) = RE_UNIDENTIFIED.captures(line) {
                flush_pending(&active_header, &mut pending_lines, &mut mods);
                unidentified = true;
                unidentified_tier = cap.get(1).and_then(|m| m.as_str().parse::<u8>().ok());
                section_had_props = true;
                continue;
            }

            // Status flags.
            match line.as_str() {
                "Corrupted" => {
                    flush_pending(&active_header, &mut pending_lines, &mut mods);
                    corrupted = true;
                    section_had_props = true;
                    continue;
                }
                "Twice Corrupted" => {
                    flush_pending(&active_header, &mut pending_lines, &mut mods);
                    corrupted = true;
                    twice_corrupted = true;
                    section_had_props = true;
                    continue;
                }
                "Unmodifiable" => {
                    flush_pending(&active_header, &mut pending_lines, &mut mods);
                    corrupted = true;
                    section_had_props = true;
                    continue;
                }
                "Mirrored" => {
                    flush_pending(&active_header, &mut pending_lines, &mut mods);
                    mirrored = true;
                    section_had_props = true;
                    continue;
                }
                "Sanctified" => {
                    flush_pending(&active_header, &mut pending_lines, &mut mods);
                    sanctified = true;
                    section_had_props = true;
                    continue;
                }
                "Fractured Item" => {
                    flush_pending(&active_header, &mut pending_lines, &mut mods);
                    is_fractured = true;
                    section_had_props = true;
                    continue;
                }
                _ => {}
            }

            // Properties (only treat as property lines when there is no active mod header).
            if active_header.is_none()
                && try_parse_property(
                    line,
                    &mut ilvl,
                    &mut quality,
                    &mut catalyst_type,
                    &mut sockets,
                    &mut stack_size,
                    &mut gem_level,
                    &mut spirit,
                    &mut map_tier,
                    &mut area_level,
                    &mut map_iir,
                    &mut map_packsize,
                    &mut weapon,
                    &mut armour,
                    &rarity,
                    &item_class,
                    &base_type,
                )
            {
                section_had_props = true;
                seen_ilvl_or_props = true;
                continue;
            }

            // Currency/Gem sections without mod headers contain usage descriptions, not tradeable gear mods.
            if active_header.is_none() && matches!(rarity, Rarity::Currency | Rarity::Gem) {
                continue;
            }

            // Plain Normal items shouldn't turn random descriptive text into explicit mods unless tagged.
            let (stripped_line, suffix_kind) = strip_mod_suffixes(line);
            if active_header.is_none()
                && !section_had_mod_header
                && rarity == Rarity::Normal
                && suffix_kind.is_none()
            {
                continue;
            }

            // Skip plain lines that look like `Key: Value` property headers we don't care about (e.g. `Weapon Range: 1.4 metres`, `Charm Slots: 1`).
            if active_header.is_none() && is_untracked_property_line(&stripped_line, suffix_kind) {
                section_had_props = true;
                continue;
            }

            // Skip pure parenthetical reminder lines (single- or multi-line) from Ctrl+Alt+C payloads.
            let sl_trim = stripped_line.trim();
            if sl_trim.starts_with('(') {
                if sl_trim.ends_with(')') && sl_trim.len() > 2 {
                    continue;
                }
                in_paren_block = true;
                continue;
            }
            if !stripped_line.is_empty() {
                if active_header.is_some() {
                    pending_lines.push((stripped_line, suffix_kind));
                } else {
                    // In plain Ctrl+C format, each line is its own mod.
                    let kind = suffix_kind.unwrap_or(if rarity == Rarity::Unique {
                        ModKind::Unique
                    } else {
                        ModKind::Explicit
                    });
                    mods.push(build_mod(&stripped_line, kind, None, None, None));
                }
            }
        }

        flush_pending(&active_header, &mut pending_lines, &mut mods);
        if section_had_props {
            seen_ilvl_or_props = true;
        }
    }

    let weapon_props = weapon.has_any().then_some(weapon);
    let armour_props = armour.has_any().then_some(armour);
    if mods.iter().any(|m| m.kind == ModKind::Fractured) {
        is_fractured = true;
    }
    let (open_prefixes, open_suffixes) = compute_open_affixes(rarity, &item_class, &mods);

    let mut clean_base = base_type;
    if rarity == Rarity::Normal || unidentified {
        for pfx in ["Superior ", "Exceptional "] {
            if let Some(stripped) = clean_base.strip_prefix(pfx) {
                clean_base = stripped.trim().to_string();
                break;
            }
        }
    }
    if map_tier.is_none() && item_class.to_ascii_lowercase().contains("waystone") {
        if let Some(cap) = RE_WAYSTONE_TIER_BASE.captures(&clean_base) {
            map_tier = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
        }
    }
    if let Some(cap) = RE_UNCUT_GEM_BASE.captures(&clean_base) {
        if gem_level.is_none() {
            gem_level = cap.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        }
        clean_base = cap.get(1).unwrap().as_str().trim().to_string();
    }

    Ok(ParsedItem {
        item_class,
        rarity,
        name,
        base_type: clean_base,
        ilvl,
        quality,
        catalyst_type,
        sockets,
        corrupted,
        twice_corrupted,
        unidentified,
        unidentified_tier,
        mirrored,
        sanctified,
        is_fractured,
        open_prefixes,
        open_suffixes,
        stack_size,
        gem_level,
        spirit,
        map_tier,
        area_level,
        map_iir,
        map_packsize,
        requirements,
        weapon_props,
        armour_props,
        mods,
        raw_text: normalized,
    })
}

fn compute_open_affixes(rarity: Rarity, item_class: &str, mods: &[ItemMod]) -> (u8, u8) {
    let low_cls = item_class.to_ascii_lowercase();
    let max_per_side: u8 = match rarity {
        Rarity::Magic => 1,
        Rarity::Rare => {
            if low_cls.contains("jewel") || low_cls.contains("tablet") || low_cls.contains("relic")
            {
                2
            } else {
                3
            }
        }
        _ => return (0, 0),
    };

    let explicit_mods: Vec<&ItemMod> = mods
        .iter()
        .filter(|m| {
            matches!(
                m.kind,
                ModKind::Explicit | ModKind::Fractured | ModKind::Desecrated | ModKind::Crafted
            )
        })
        .collect();
    let has_affix_tags = explicit_mods.iter().any(|m| m.affix.is_some());
    if has_affix_tags {
        let prefixes = explicit_mods
            .iter()
            .filter(|m| m.affix == Some(AffixType::Prefix))
            .count() as u8;
        let suffixes = explicit_mods
            .iter()
            .filter(|m| m.affix == Some(AffixType::Suffix))
            .count() as u8;
        (
            max_per_side.saturating_sub(prefixes),
            max_per_side.saturating_sub(suffixes),
        )
    } else {
        let total = explicit_mods.len() as u8;
        let max_total = max_per_side * 2;
        if total >= max_total {
            (0, 0)
        } else {
            let rem = max_total - total;
            (rem.div_ceil(2), rem / 2)
        }
    }
}

fn parse_rarity(s: &str) -> Rarity {
    match s.to_ascii_lowercase().as_str() {
        "normal" => Rarity::Normal,
        "magic" => Rarity::Magic,
        "rare" => Rarity::Rare,
        "unique" => Rarity::Unique,
        "currency" => Rarity::Currency,
        "gem" => Rarity::Gem,
        _ => Rarity::Other,
    }
}

fn resolve_name_and_base(
    rarity: Rarity,
    name_lines: &[String],
    known_bases: &[String],
) -> (Option<String>, String) {
    match name_lines.len() {
        0 => (None, String::new()),
        1 => {
            let line = name_lines[0].clone();
            if rarity == Rarity::Magic && !known_bases.is_empty() {
                if let Some(base) = find_longest_base(&line, known_bases) {
                    return (Some(line), base.to_string());
                }
            }
            (None, line)
        }
        _ => (Some(name_lines[0].clone()), name_lines[1].clone()),
    }
}

fn find_longest_base<'a>(magic_line: &str, known_bases: &'a [String]) -> Option<&'a str> {
    let lower = magic_line.to_ascii_lowercase();
    let mut best: Option<&'a str> = None;
    for base in known_bases {
        let b = base.trim();
        if b.is_empty() {
            continue;
        }
        let b_low = b.to_ascii_lowercase();
        if let Some(pos) = lower.find(&b_low) {
            let start_ok =
                pos == 0 || !magic_line[..pos].ends_with(|c: char| c.is_ascii_alphanumeric());
            let end = pos + b_low.len();
            let end_ok = end == lower.len()
                || !magic_line[end..].starts_with(|c: char| c.is_ascii_alphanumeric());
            if start_ok && end_ok && best.is_none_or(|prev| b.len() > prev.len()) {
                best = Some(b);
            }
        }
    }
    best
}

struct ModHeader {
    kind: ModKind,
    affix: Option<AffixType>,
    tier: Option<u8>,
    name: Option<String>,
}

fn parse_mod_header(line: &str) -> Option<ModHeader> {
    let inner = line.trim_start_matches('{').trim_end_matches('}').trim();
    if inner.is_empty() {
        return None;
    }

    let left = inner.split(['—', '–']).next().unwrap_or(inner).trim();
    let low = left.to_ascii_lowercase();

    let kind = if low.contains("implicit") {
        ModKind::Implicit
    } else if low.contains("fractured") {
        ModKind::Fractured
    } else if low.contains("desecrated") {
        ModKind::Desecrated
    } else if low.contains("rune") || low.contains("augment") {
        ModKind::Rune
    } else if low.contains("enchant") || low.contains("enhancement") {
        ModKind::Enchant
    } else if low.contains("crafted") {
        ModKind::Crafted
    } else if low.contains("unique") {
        ModKind::Unique
    } else {
        ModKind::Explicit
    };

    let affix = if low.contains("prefix") {
        Some(AffixType::Prefix)
    } else if low.contains("suffix") {
        Some(AffixType::Suffix)
    } else {
        None
    };

    let tier = RE_TIER
        .captures(left)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u8>().ok());

    let name = RE_MOD_NAME
        .captures(left)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());

    Some(ModHeader {
        kind,
        affix,
        tier,
        name,
    })
}

fn strip_mod_suffixes(line: &str) -> (String, Option<ModKind>) {
    let mut cur = line.trim().to_string();
    let mut kind: Option<ModKind> = None;

    // Strip any stacked suffixes like `(augmented) (implicit)`.
    while let Some(cap) = RE_SUFFIX_TAG.captures(&cur) {
        let tag = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let found = match tag {
            "implicit" => Some(ModKind::Implicit),
            "rune" => Some(ModKind::Rune),
            "enchant" => Some(ModKind::Enchant),
            "desecrated" => Some(ModKind::Desecrated),
            "fractured" => Some(ModKind::Fractured),
            "crafted" => Some(ModKind::Crafted),
            _ => None, // (augmented), (mutated) keep earlier/higher-priority kind
        };
        if found.is_some() && kind.is_none() {
            kind = found;
        }
        let m = cap.get(0).unwrap();
        cur = cur[..m.start()].trim().to_string();
    }

    (strip_markup(&cur), kind)
}

fn build_mod(
    raw_text: &str,
    kind: ModKind,
    affix: Option<AffixType>,
    tier: Option<u8>,
    mod_name: Option<String>,
) -> ItemMod {
    let raw_no_commas = strip_number_commas(raw_text);
    let mut ranges = Vec::new();
    let mut cleaned = String::new();
    let mut last = 0usize;

    for cap in RE_INLINE_RANGE.captures_iter(&raw_no_commas) {
        let m = cap.get(0).unwrap();
        cleaned.push_str(&raw_no_commas[last..m.start()]);
        let val = cap.get(1).unwrap().as_str();
        cleaned.push_str(val);
        if let (Ok(lo), Ok(hi)) = (
            cap.get(2).unwrap().as_str().parse::<f64>(),
            cap.get(3).unwrap().as_str().parse::<f64>(),
        ) {
            ranges.push((lo.min(hi), lo.max(hi)));
        }
        last = m.end();
    }
    cleaned.push_str(&raw_no_commas[last..]);

    // Remove stray `(unscalable value)`, ` — Unscalable Value`, `()`, and `(...)` markers.
    let text = RE_UNSCALABLE_SUFFIX
        .replace_all(&cleaned, "")
        .trim()
        .to_string();
    let values: Vec<f64> = RE_NUMBER
        .captures_iter(&text)
        .filter_map(|c| c.get(1)?.as_str().parse::<f64>().ok())
        .collect();

    ItemMod {
        text,
        values,
        kind,
        affix,
        tier,
        mod_name,
        ranges,
    }
}

fn parse_requirements(sec: &[String], req: &mut Requirements) {
    for line in sec {
        if let Some(rest) = line.strip_prefix("Requires:") {
            for part in rest.split(',') {
                let p = part.trim();
                let low = p.to_ascii_lowercase();
                if low.starts_with("level") {
                    req.level = parse_first_u32(p).or(req.level);
                } else if low.ends_with("strength") || low.ends_with("str") {
                    req.str_req = parse_first_u32(p).or(req.str_req);
                } else if low.ends_with("dexterity") || low.ends_with("dex") {
                    req.dex_req = parse_first_u32(p).or(req.dex_req);
                } else if low.ends_with("intelligence") || low.ends_with("int") {
                    req.int_req = parse_first_u32(p).or(req.int_req);
                }
            }
        } else if let Some(rest) = line.strip_prefix("Level:") {
            req.level = parse_first_u32(rest);
        } else if let Some(rest) = line
            .strip_prefix("Strength:")
            .or_else(|| line.strip_prefix("Str:"))
        {
            req.str_req = parse_first_u32(rest);
        } else if let Some(rest) = line
            .strip_prefix("Dexterity:")
            .or_else(|| line.strip_prefix("Dex:"))
        {
            req.dex_req = parse_first_u32(rest);
        } else if let Some(rest) = line
            .strip_prefix("Intelligence:")
            .or_else(|| line.strip_prefix("Int:"))
        {
            req.int_req = parse_first_u32(rest);
        }
    }
}

fn parse_first_u32(s: &str) -> Option<u32> {
    let clean = s.replace([',', ' '], "");
    let digits: String = clean
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().ok()
}

fn parse_first_f64(s: &str) -> Option<f64> {
    let clean = strip_number_commas(s);
    RE_NUMBER
        .captures(&clean)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())
}

#[allow(clippy::too_many_arguments)]
fn try_parse_property(
    line: &str,
    ilvl: &mut Option<u32>,
    quality: &mut Option<u32>,
    catalyst_type: &mut Option<String>,
    sockets: &mut u32,
    stack_size: &mut Option<(u32, u32)>,
    gem_level: &mut Option<u32>,
    spirit: &mut Option<f64>,
    map_tier: &mut Option<u32>,
    area_level: &mut Option<u32>,
    map_iir: &mut Option<u32>,
    map_packsize: &mut Option<u32>,
    weapon: &mut WeaponProps,
    armour: &mut ArmourProps,
    rarity: &Rarity,
    item_class: &str,
    base_type: &str,
) -> bool {
    if line.starts_with("Requires:") {
        return true;
    }
    if let Some(cap) = RE_ILVL.captures(line) {
        *ilvl = cap.get(1).and_then(|m| m.as_str().parse().ok());
        return true;
    }
    if let Some(cap) = RE_QUALITY.captures(line) {
        if let Some(tag) = cap.get(1) {
            let cleaned = tag.as_str().trim().trim_end_matches(" Modifiers").trim();
            if !cleaned.is_empty() {
                *catalyst_type = Some(cleaned.to_string());
            }
        }
        *quality = cap.get(2).and_then(|m| m.as_str().parse().ok());
        return true;
    }
    if let Some(rest) = line.strip_prefix("Sockets:") {
        let count = rest
            .split_whitespace()
            .filter(|tok| !tok.is_empty())
            .count() as u32;
        *sockets = count;
        return true;
    }
    if let Some(cap) = RE_STACK.captures(line) {
        let a = cap
            .get(1)
            .and_then(|m| m.as_str().replace([',', '.'], "").parse::<u32>().ok());
        let b = cap
            .get(2)
            .and_then(|m| m.as_str().replace([',', '.'], "").parse::<u32>().ok());
        if let (Some(cur), Some(max)) = (a, b) {
            *stack_size = Some((cur, max));
        }
        return true;
    }
    if let Some(cap) = RE_MAP_TIER.captures(line) {
        *map_tier = cap.get(1).and_then(|m| m.as_str().parse().ok());
        return true;
    }
    if let Some(rest) = line.strip_prefix("Area Level:") {
        *area_level = parse_first_u32(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Item Rarity:") {
        if map_tier.is_some() || line.contains('%') {
            *map_iir = parse_first_u32(rest);
            return true;
        }
    }
    if let Some(rest) = line
        .strip_prefix("Monster Pack Size:")
        .or_else(|| line.strip_prefix("Pack Size:"))
    {
        *map_packsize = parse_first_u32(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Spirit:") {
        *spirit = parse_first_f64(rest);
        return true;
    }
    if *rarity == Rarity::Gem
        || item_class.to_ascii_lowercase().contains("gem")
        || base_type.to_ascii_lowercase().starts_with("uncut ")
    {
        if let Some(cap) = RE_LEVEL.captures(line) {
            *gem_level = cap.get(1).and_then(|m| m.as_str().parse().ok());
            return true;
        }
    }
    if let Some(rest) = line.strip_prefix("Physical Damage:") {
        let clean = strip_number_commas(rest);
        if let Some(cap) = RE_RANGE_PAIR.captures(&clean) {
            weapon.phys_min = cap.get(1).and_then(|m| m.as_str().parse().ok());
            weapon.phys_max = cap.get(2).and_then(|m| m.as_str().parse().ok());
        }
        return true;
    }
    if let Some(rest) = line.strip_prefix("Elemental Damage:") {
        let clean = strip_number_commas(rest);
        weapon.ele_ranges.clear();
        for cap in RE_RANGE_PAIR.captures_iter(&clean) {
            if let (Ok(lo), Ok(hi)) = (
                cap.get(1).unwrap().as_str().parse::<f64>(),
                cap.get(2).unwrap().as_str().parse::<f64>(),
            ) {
                weapon.ele_ranges.push((lo, hi));
            }
        }
        return true;
    }
    if let Some(rest) = line
        .strip_prefix("Fire Damage:")
        .or_else(|| line.strip_prefix("Cold Damage:"))
        .or_else(|| line.strip_prefix("Lightning Damage:"))
    {
        let clean = strip_number_commas(rest);
        for cap in RE_RANGE_PAIR.captures_iter(&clean) {
            if let (Ok(lo), Ok(hi)) = (
                cap.get(1).unwrap().as_str().parse::<f64>(),
                cap.get(2).unwrap().as_str().parse::<f64>(),
            ) {
                weapon.ele_ranges.push((lo, hi));
            }
        }
        return true;
    }
    if let Some(rest) = line.strip_prefix("Chaos Damage:") {
        let clean = strip_number_commas(rest);
        if let Some(cap) = RE_RANGE_PAIR.captures(&clean) {
            if let (Ok(lo), Ok(hi)) = (
                cap.get(1).unwrap().as_str().parse::<f64>(),
                cap.get(2).unwrap().as_str().parse::<f64>(),
            ) {
                weapon.chaos_range = Some((lo, hi));
            }
        }
        return true;
    }
    if let Some(rest) = line.strip_prefix("Attacks per Second:") {
        weapon.aps = parse_first_f64(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Critical Hit Chance:") {
        weapon.crit_chance = parse_first_f64(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Armour:") {
        armour.armour = parse_first_f64(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Evasion Rating:") {
        armour.evasion = parse_first_f64(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Energy Shield:") {
        armour.energy_shield = parse_first_f64(rest);
        return true;
    }
    if let Some(rest) = line.strip_prefix("Block chance:") {
        armour.block = parse_first_f64(rest);
        return true;
    }
    false
}

fn is_help_or_note_line(line: &str) -> bool {
    let l = line.trim().to_ascii_lowercase();
    l.starts_with("note:")
        || l.starts_with("place into")
        || l.starts_with("right click")
        || l.starts_with("right-click")
        || l.starts_with("can only be socketed")
        || l.starts_with("can be used in a ")
        || l.starts_with("used automatically when ")
        || l.starts_with("shift click")
        || l.starts_with("shift-click")
        || l.starts_with("use this item")
        || l.starts_with("hold shift")
}

fn is_untracked_property_line(line: &str, suffix_kind: Option<ModKind>) -> bool {
    if suffix_kind.is_some() {
        return false;
    }
    // Untracked metadata lines like `Weapon Range: 1.4 metres`, `Reload Time: 0.8s`.
    let prefixes = [
        "Weapon Range:",
        "Reload Time:",
        "Charm Slots:",
        "Spirit:",
        "Cooldown Time:",
        "Cast Time:",
        "Mana Cost:",
        "Mana Multiplier:",
        "Reservation:",
        "Duration:",
        "Waystone Tier:",
        "Item Quantity:",
        "Item Rarity:",
        "Monster Pack Size:",
        "Pack Size:",
        "Monster Level:",
        "Magic Monsters:",
        "Rare Monsters:",
        "Monster Rarity:",
        "Waystone Drop Chance:",
        "Monster Effectiveness:",
        "Runic Ward:",
        "Limited to:",
        "Revives Available:",
        "Area Level:",
        "Charges:",
        "Currently has ",
        "Uses:",
        "Recovers ",
        "Lasts ",
        "Consumes ",
        "Bows",
        "Crossbows",
        "Wands",
        "Staves",
        "Quarterstaves",
        "Sceptres",
        "Spears",
        "One Hand ",
        "Two Hand ",
        "Body Armour",
        "Helmet",
        "Gloves",
        "Boots",
        "Shield",
        "Buckler",
        "Targe",
        "Focus",
        "Ring",
        "Amulet",
        "Belt",
    ];
    prefixes.iter().any(|p| line.starts_with(p))
}

fn is_advanced_unique_flavour_section(
    sec: &[String],
    rarity: &Rarity,
    seen_ilvl_or_props: bool,
    has_mods: bool,
) -> bool {
    if *rarity != Rarity::Unique || !seen_ilvl_or_props || !has_mods {
        return false;
    }
    sec.iter().all(|l| {
        let t = l.trim();
        !t.starts_with('{')
            && !matches!(
                t,
                "Corrupted"
                    | "Twice Corrupted"
                    | "Unmodifiable"
                    | "Mirrored"
                    | "Sanctified"
                    | "Fractured Item"
            )
            && !t.starts_with("Unidentified")
            && !RE_SUFFIX_TAG.is_match(t)
    })
}

fn is_probable_flavour_section(
    sec: &[String],
    rarity: &Rarity,
    corrupted: bool,
    seen_ilvl_or_props: bool,
    has_mods: bool,
) -> bool {
    if *rarity != Rarity::Unique || !seen_ilvl_or_props || !has_mods || corrupted {
        return false;
    }
    // Flavour text on Uniques typically has no digits and no parenthetical tags.
    sec.iter().all(|l| {
        !l.chars().any(|c| c.is_ascii_digit())
            && !l.contains("(implicit)")
            && !l.contains("(rune)")
            && !l.contains("(enchant)")
            && !l.contains("(desecrated)")
            && !l.contains("(fractured)")
            && !l.starts_with("Corrupted")
            && !l.starts_with("Unidentified")
            && !l.starts_with("Mirrored")
    })
}
