use chrono::{Duration, Utc};
use poe2_price_core::{
    build_query, detect_item_archetype, estimate, parse_item_text, BuyoutKind, Confidence,
    ItemArchetype, ListingSample, PriceEngine, SearchConfig, SearchMode, StatDb,
};

#[test]
fn martial_quarterstaves_and_caster_staves_use_different_dps_routes() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    for (class, base, expected, dps) in [
        (
            "Quarterstaves",
            "Wrapped Quarterstaff",
            ItemArchetype::Attack,
            true,
        ),
        ("Staves", "Ashen Staff", ItemArchetype::Caster, false),
    ] {
        let item = parse_item_text(&format!(
            "Item Class: {class}\nRarity: Rare\nSample\n{base}\n--------\nPhysical Damage: 10-20\nLightning Damage: 30-60\nAttacks per Second: 1.25\n--------\nItem Level: 80\n--------\n15% increased Cast Speed"
        )).unwrap();
        assert_eq!(detect_item_archetype(&item), expected);
        let (_, rows) = build_query(
            &item,
            &stats,
            SearchMode::Standard,
            &SearchConfig::default(),
            None,
        );
        assert_eq!(
            rows.iter().any(|r| r.stat_id.ends_with("dps") && r.enabled),
            dps
        );
    }
}

#[test]
fn movement_speed_tier_stays_exact_through_recovery_and_manual_rows_stay_enabled() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let item = parse_item_text(
        "Item Class: Boots\nRarity: Rare\nSample\nSilk Slippers\n--------\nEnergy Shield: 130\n--------\nItem Level: 80\n--------\n35% increased Movement Speed\n+120 to maximum Life\n+35% to Fire Resistance\n+30% to Chaos Resistance"
    ).unwrap();
    let config = SearchConfig::default();
    let (_, mut rows) = build_query(&item, &stats, SearchMode::Standard, &config, None);
    let speed = rows
        .iter_mut()
        .find(|row| row.label.contains("Movement Speed"))
        .unwrap();
    assert!(speed.enabled);
    assert_eq!(speed.min, Some(35.0));
    speed.max = Some(35.0);
    for widened in [
        PriceEngine::build_relaxed_filters(&item, &rows).unwrap(),
        PriceEngine::build_thin_market_fallback(&rows, &config)
            .unwrap()
            .0,
    ] {
        let speed = widened
            .iter()
            .find(|row| row.label.contains("Movement Speed"))
            .unwrap();
        assert!(speed.enabled);
        assert_eq!((speed.min, speed.max), (Some(35.0), Some(35.0)));
    }
    let sample = rows.iter().find(|row| row.kind != "equip").unwrap().clone();
    let many = (0..12)
        .map(|i| {
            let mut row = sample.clone();
            row.stat_id = format!("explicit.manual_{i}");
            row.enabled = true;
            row
        })
        .collect();
    let (_, manual) = build_query(&item, &stats, SearchMode::Standard, &config, Some(many));
    assert_eq!(manual.iter().filter(|row| row.enabled).count(), 12);
}

#[test]
fn abundant_but_anonymous_stale_and_dissimilar_asks_do_not_get_high_confidence() {
    let now = Utc::now();
    let strong: Vec<_> = (0..12)
        .map(|i| ListingSample {
            price_ex: Some(50.0),
            account: format!("seller-{i}"),
            indexed: Some(now - Duration::minutes(20)),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        })
        .collect();
    let weak: Vec<_> = strong
        .iter()
        .cloned()
        .map(|mut ask| {
            ask.account.clear();
            ask.indexed = Some(now - Duration::days(4));
            ask.similarity_weight = 0.3;
            ask
        })
        .collect();
    let strong = estimate(&strong, now);
    let weak = estimate(&weak, now);
    assert_eq!(strong.confidence, Confidence::High);
    assert_eq!(weak.confidence, Confidence::Low);
    assert!(weak.confidence_pct < strong.confidence_pct);
    assert_eq!(weak.list_price_ex, strong.list_price_ex);
}

#[test]
fn three_charm_slots_are_required_in_emitted_queries_and_survive_recovery() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let item = parse_item_text(
        "Item Class: Belts\nRarity: Rare\nSample\nPlate Belt\n--------\nItem Level: 84\n--------\n{ Implicit Modifier }\nHas 3(1-3) Charm Slots\n--------\n+145 to maximum Life\n+125 to maximum Mana\n+43% to Fire Resistance\n+39% to Cold Resistance\n+32 to Strength",
    ).unwrap();
    let id = "implicit.stat_1416292992";
    let required = |query: &serde_json::Value| {
        query["query"]["stats"].as_array().is_some_and(|groups| {
            groups.iter().any(|group| {
                group["type"] == "and"
                    && group["filters"].as_array().unwrap().iter().any(|row| {
                        row["id"] == id && row["disabled"] == false && row["value"]["min"] == 3.0
                    })
            })
        })
    };
    for mode in [SearchMode::Broad, SearchMode::Standard, SearchMode::Narrow] {
        for force_base_preset in [Some(false), Some(true)] {
            let config = SearchConfig {
                force_base_preset,
                ..SearchConfig::default()
            };
            let (query, mut rows) = build_query(&item, &stats, mode, &config, None);
            assert!(required(&query), "{mode:?} {force_base_preset:?}: {query}");
            for retry in [
                PriceEngine::build_relaxed_filters(&item, &rows),
                PriceEngine::build_thin_market_fallback(&rows, &config).map(|result| result.0),
            ]
            .into_iter()
            .flatten()
            {
                let (query, _) = build_query(&item, &stats, mode, &config, Some(retry));
                assert!(required(&query));
            }
            rows.iter_mut()
                .find(|row| row.stat_id == id)
                .unwrap()
                .enabled = false;
            let (query, _) = build_query(&item, &stats, mode, &config, Some(rows));
            assert!(!query["query"]["stats"].to_string().contains(id));
        }
    }
}

#[test]
fn coherent_jewellery_checks_prefer_strong_pairs_but_keep_a_close_split() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let checked = |class: &str, base: &str, rolls: &str| {
        let item = parse_item_text(&format!(
            "Item Class: {class}\nRarity: Rare\nSample\n{base}\n--------\nItem Level: 84\n--------\n{rolls}"
        )).unwrap();
        let (query, rows) = build_query(
            &item,
            &stats,
            SearchMode::Standard,
            &SearchConfig::default(),
            None,
        );
        let filters = query["query"]["stats"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["filters"].as_array().unwrap())
            .map(|stat| stat["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        rows.into_iter()
            .filter(|row| row.enabled && filters.contains(&row.stat_id.as_str()))
            .map(|row| row.label.to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let attack = checked("Rings", "Ruby Ring",
        "Adds 14 to 28 Physical Damage to Attacks\nAdds 18 to 32 Cold Damage to Attacks\n18% increased Cast Speed\n+105 to maximum Life\n+40% to Fire Resistance");
    assert!(attack.contains("physical damage") && attack.contains("cold damage"));
    assert!(!attack.contains("cast speed"));

    let caster = checked("Amulets", "Gold Amulet",
        "+3 to Level of all Spell Skills\n+44 to Spirit\n18% increased Cast Speed\nAdds 14 to 28 Physical Damage to Attacks\n+105 to maximum Life\n+40% to Fire Resistance");
    assert!(
        caster.contains("spell skills")
            && caster.contains("spirit")
            && caster.contains("cast speed")
    );
    assert!(!caster.contains("physical damage"));

    let close = checked(
        "Rings",
        "Ruby Ring",
        "Adds 14 to 28 Physical Damage to Attacks\n18% increased Cast Speed\n+105 to maximum Life",
    );
    assert!(close.contains("physical damage") && close.contains("cast speed"));
}

#[test]
fn crafting_base_retry_keeps_defining_rolls_and_never_undoes_manual_disables() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let item = parse_item_text(
        "Item Class: Wands\nRarity: Magic\nAttuned Wand\n--------\nItem Level: 84\n--------\n{ Prefix Modifier (Tier: 1) }\n+3 to Level of all Spell Skills\n{ Suffix Modifier (Tier: 1) }\n18% increased Cast Speed"
    ).unwrap();
    assert_eq!(
        poe2_price_core::classify_item(&item),
        poe2_price_core::ItemRoute::CraftingBase
    );
    let config = SearchConfig::default();
    let (_, rows) = build_query(&item, &stats, SearchMode::Narrow, &config, None);
    let relaxed = PriceEngine::build_relaxed_filters(&item, &rows).unwrap();
    let skills = relaxed
        .iter()
        .find(|row| row.label.contains("Spell Skills"))
        .unwrap();
    assert!(skills.enabled);
    assert_eq!((skills.min, skills.max), (Some(3.0), Some(3.0)));
    let skills_id = skills.stat_id.clone();
    let (query, _) = build_query(&item, &stats, SearchMode::Narrow, &config, Some(relaxed));
    assert!(query["query"]["stats"].to_string().contains(&skills_id));
    let mut fractured = rows.clone();
    fractured
        .iter_mut()
        .find(|row| row.label.contains("Cast Speed"))
        .unwrap()
        .kind = "fractured".into();
    assert!(PriceEngine::build_relaxed_filters(&item, &fractured).is_none());
    let mut edited = rows;
    edited
        .iter_mut()
        .find(|row| row.label.contains("Spell Skills"))
        .unwrap()
        .enabled = false;
    let recovered = PriceEngine::build_relaxed_filters(&item, &edited).unwrap();
    assert!(
        !recovered
            .iter()
            .find(|row| row.label.contains("Spell Skills"))
            .unwrap()
            .enabled
    );
}
