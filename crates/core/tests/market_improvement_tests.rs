use poe2_price_core::{
    build_query, parse_item_text, parse_listing_json, score_listing_similarity,
    unique_roll_filters, KnnPredictor, NinjaPrices, PriceEngine, PriceSource, PriceThresholds,
    SearchConfig, SearchMode, StatDb, TradeClient, TradeCurrency,
};
use serde_json::json;

const STATS: &str = include_str!("fixtures/stats.json");

#[test]
fn currency_filter_uses_trade2_price_option_and_keeps_old_config_default() {
    let stats = StatDb::from_json_str(STATS).unwrap();
    let item = parse_item_text(
        "Item Class: Belts\nRarity: Rare\nTest\nUtility Belt\n--------\nItem Level: 80\n--------\n+145 to maximum Life",
    ).unwrap();
    let mut previous = serde_json::to_value(SearchConfig::default()).unwrap();
    previous.as_object_mut().unwrap().remove("trade_currency");
    let default: SearchConfig = serde_json::from_value(previous).unwrap();
    assert_eq!(default.trade_currency, TradeCurrency::Any);
    for (currency, option) in [
        (TradeCurrency::Any, None),
        (TradeCurrency::Exalted, Some("exalted")),
        (TradeCurrency::Divine, Some("divine")),
        (TradeCurrency::Chaos, Some("chaos")),
    ] {
        let config = SearchConfig {
            trade_currency: currency,
            ..default.clone()
        };
        let (query, _) = build_query(&item, &stats, SearchMode::Standard, &config, None);
        assert_eq!(
            query
                .pointer("/query/filters/trade_filters/filters/price/option")
                .and_then(|v| v.as_str()),
            option,
        );
        if let Some(expected) = option {
            let link = TradeClient::trade_query_url("Test League", &query);
            let body = link.split_once("?q=").unwrap().1;
            assert!(urlencoding::decode(body)
                .unwrap()
                .contains(&format!("\"price\":{{\"option\":\"{expected}\"}}")));
        }
    }
}

#[test]
fn rare_build_weighting_distinguishes_weapons_and_jewellery_without_altering_asks() {
    let ninja = NinjaPrices::default();
    let make_listing = |mods: &[&str]| {
        parse_listing_json(
            &json!({
                "listing": { "price": { "amount": 48, "currency": "exalted" } },
                "item": { "explicitMods": mods }
            }),
            &ninja,
        )
        .unwrap()
    };
    for (item_class, base, user_mods, same_build, other_build) in [
        (
            "Wands",
            "Attuned Wand",
            [
                "+4 to Level of all Fire Spell Skills",
                "20% increased Cast Speed",
            ],
            [
                "+4 to Level of all Fire Spell Skills",
                "20% increased Cast Speed",
            ],
            [
                "+4 to Level of all Cold Spell Skills",
                "20% increased Cast Speed",
            ],
        ),
        (
            "Amulets",
            "Gold Amulet",
            [
                "+2 to Level of all Melee Skills",
                "12% increased Attack Speed",
            ],
            [
                "+2 to Level of all Melee Skills",
                "12% increased Attack Speed",
            ],
            [
                "+2 to Level of all Spell Skills",
                "12% increased Cast Speed",
            ],
        ),
    ] {
        let raw = format!(
            "Item Class: {item_class}\nRarity: Rare\nTest\n{base}\n--------\nItem Level: 80\n--------\n{}",
            user_mods.join("\n"),
        );
        let item = parse_item_text(&raw).unwrap();
        let aligned = make_listing(&same_build);
        let mismatched = make_listing(&other_build);
        let (good, _) = score_listing_similarity(&item, &aligned);
        let (bad, summary) = score_listing_similarity(&item, &mismatched);
        assert!(good > bad, "{item_class}: {good} <= {bad}");
        assert!(summary.is_some());
        assert_eq!(aligned.price_amount, mismatched.price_amount);
        assert_eq!(aligned.price_ex, mismatched.price_ex);
    }
}

#[test]
fn same_total_weapon_dps_does_not_hide_a_different_damage_mix() {
    let sword = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nTest\nGreatsword\n--------\nPhysical Damage: 200-400\nAttacks per Second: 1.00\n--------\nItem Level: 80\n--------\n100% increased Physical Damage",
    ).unwrap();
    let make_listing = |pdps, edps| {
        parse_listing_json(
            &json!({
                "listing": { "price": { "amount": 48, "currency": "exalted" } },
                "item": { "extended": { "dps": 300, "pdps": pdps, "edps": edps } }
            }),
            &NinjaPrices::default(),
        )
        .unwrap()
    };
    let aligned = score_listing_similarity(&sword, &make_listing(300, 0));
    let mismatched = score_listing_similarity(&sword, &make_listing(30, 270));
    assert!(aligned.0 > mismatched.0);
    assert_eq!(mismatched.1.as_deref(), Some("Different damage mix"));
}

#[test]
fn unique_roll_presets_apply_to_broad_search_and_preserve_explicit_overrides() {
    let stats = StatDb::from_json_str(STATS).unwrap();
    let config = SearchConfig::default();
    let astramentis = parse_item_text(
        "Item Class: Amulets\nRarity: Unique\nAstramentis\nStellar Amulet\n--------\nItem Level: 80\n--------\n+6(5-7) to all Attributes (implicit)\n--------\n{ Unique Modifier }\n+71(50-100) to all Attributes",
    ).unwrap();
    let ingenuity = parse_item_text(
        "Item Class: Belts\nRarity: Unique\nIngenuity\nUtility Belt\n--------\nItem Level: 80\n--------\n{ Unique Modifier }\n25(20-30)% increased bonuses gained from left Equipped Ring\n27(20-30)% increased bonuses gained from right Equipped Ring",
    ).unwrap();
    let legacy = parse_item_text(
        "Item Class: Belts\nRarity: Unique\nIngenuity\nUtility Belt\n--------\nItem Level: 80\n--------\n{ Unique Modifier }\n62(40-80)% increased bonuses gained from Equipped Rings",
    ).unwrap();
    for (item, expected) in [
        (astramentis, vec!["All attributes"]),
        (ingenuity, vec!["Left ring effect", "Right ring effect"]),
        (legacy, vec!["Legacy ring effect"]),
    ] {
        let (query, mut rows) = build_query(&item, &stats, SearchMode::Broad, &config, None);
        assert_eq!(unique_roll_filters(&item, &rows), expected);
        for filter in rows.iter().filter(|row| row.enabled) {
            let group = query["query"]["stats"]
                .as_array()
                .unwrap()
                .iter()
                .find(|group| {
                    group["filters"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|s| s["id"] == filter.stat_id)
                })
                .unwrap();
            let members = group["filters"].as_array().unwrap();
            assert!(
                group["type"] == "and"
                    || (group["type"] == "count"
                        && group["value"]["min"] == 1
                        && members.iter().all(|member| {
                            member["id"] == filter.stat_id
                                || filter.alt_ids.iter().any(|alt| member["id"] == *alt)
                        })),
                "roll {} must have its own requirement",
                filter.stat_id,
            );
            let stat = members.iter().find(|s| s["id"] == filter.stat_id).unwrap();
            assert!(stat["value"]["min"].as_f64().unwrap() < filter.value);
            assert!(stat["value"]["max"].as_f64().unwrap() > filter.value);
        }
        if expected.len() == 2 {
            let row = rows.iter_mut().find(|row| row.enabled).unwrap();
            row.enabled = false;
            let turned_off = row.stat_id.clone();
            let (edited_query, edited_rows) = build_query(
                &item,
                &stats,
                SearchMode::Broad,
                &config,
                Some(rows.clone()),
            );
            assert_eq!(unique_roll_filters(&item, &edited_rows).len(), 1);
            assert!(!edited_query["query"]["stats"]
                .to_string()
                .contains(&turned_off));
        }
        for row in &mut rows {
            row.enabled = false;
        }
        let (_, edited) = build_query(&item, &stats, SearchMode::Broad, &config, Some(rows));
        assert!(unique_roll_filters(&item, &edited).is_empty());
    }
}

#[test]
fn perfect_advanced_unique_rolls_keep_exact_bounds_in_standard_and_narrow() {
    let stats = StatDb::from_json_str(STATS).unwrap();
    let config = SearchConfig::default();
    let item = parse_item_text(
        "Item Class: Belts\nRarity: Unique\nIngenuity\nUtility Belt\n--------\nItem Level: 80\n--------\n{ Unique Modifier }\n30(20-30)% increased bonuses gained from left Equipped Ring\n27(20-30)% increased bonuses gained from right Equipped Ring",
    ).unwrap();
    for mode in [SearchMode::Standard, SearchMode::Narrow] {
        let (_, rows) = build_query(&item, &stats, mode, &config, None);
        let perfect = rows
            .iter()
            .find(|row| row.stat_id == "explicit.stat_513747733")
            .unwrap();
        assert!(perfect.enabled);
        assert_eq!((perfect.min, perfect.max), (Some(30.0), Some(30.0)));
    }
}

#[tokio::test]
async fn selected_currency_and_filter_edits_apply_to_previews_without_forcing_ninja_to_trade() {
    let path = std::env::temp_dir().join(format!(
        "poe2-currency-config-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let mut ninja = NinjaPrices::empty("Test");
    ninja.divine_in_ex = Some(250.0);
    ninja.by_name.insert("divine orb".into(), 250.0);
    let trade = std::sync::Arc::new(TradeClient::new().unwrap());
    // The test fails without sending a network request if the check reaches Trade2.
    trade.fetch_limiter.mark_rate_limited(60);
    let engine = PriceEngine::new(
        trade,
        StatDb::from_json_str(STATS).unwrap(),
        ninja,
        KnnPredictor::load(path.join("data/observations.jsonl")),
        "Test".into(),
        SearchConfig::default(),
        PriceThresholds::default(),
        10,
        path.join("cache"),
    );
    engine.set_trade_currency(TradeCurrency::Divine);
    let item = parse_item_text(include_str!("fixtures/rare_ring_plain.txt")).unwrap();
    let default = engine.predict_instant(&item, SearchMode::Standard);
    assert!(default.matches_listing_currency(TradeCurrency::Divine));
    let mut selected = default.filters;
    for row in &mut selected {
        row.enabled = false;
    }
    let edited =
        engine.predict_instant_with_filters(&item, SearchMode::Standard, None, Some(selected));
    assert!(edited.matches_listing_currency(TradeCurrency::Divine));
    assert!(edited.filters.iter().all(|row| !row.enabled));
    let divine = parse_item_text(include_str!("fixtures/divine_orb.txt")).unwrap();
    let result = engine
        .check_with_config(divine, SearchMode::Standard, Some(Vec::new()), None)
        .await;
    assert_eq!(result.source, PriceSource::Ninja);
    assert_eq!(result.estimate.list_price_ex, 250.0);
}

#[test]
fn rare_builds_keep_minion_skill_levels_without_counting_nonplayer_speed_or_crit() {
    let item = parse_item_text(
        "Item Class: Amulets\nRarity: Rare\nTest\nGold Amulet\n--------\nItem Level: 80\n--------\n+3 to Level of all Minion Skills",
    ).unwrap();
    let make_listing = |mods: &[&str]| {
        parse_listing_json(
            &json!({
                "listing": {"price": {"amount": 48, "currency": "exalted"}},
                "item": {"explicitMods": mods}
            }),
            &NinjaPrices::default(),
        )
        .unwrap()
    };
    let matching =
        score_listing_similarity(&item, &make_listing(&["+3 to Level of all Minion Skills"]));
    let with_nonplayer = score_listing_similarity(
        &item,
        &make_listing(&[
            "+3 to Level of all Minion Skills",
            "Minions have 30% increased Attack Speed",
            "Allies in your Presence have 40% increased Critical Hit Chance",
        ]),
    );
    let missing_skills = score_listing_similarity(
        &item,
        &make_listing(&["Minions have 30% increased Attack Speed"]),
    );
    assert_eq!(matching, with_nonplayer);
    assert!(missing_skills.0 < matching.0);

    let unique = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Unique\nTest\nGreatsword\n--------\nPhysical Damage: 200-400\nAttacks per Second: 1.00\n--------\nItem Level: 80",
    ).unwrap();
    let high_speed = parse_listing_json(
        &json!({
            "listing": {"price": {"amount": 48, "currency": "exalted"}},
            "item": {"explicitMods": ["25% increased Attack Speed"], "extended": {"dps": 300}}
        }),
        &NinjaPrices::default(),
    )
    .unwrap();
    assert_eq!(
        score_listing_similarity(&unique, &high_speed).1.as_deref(),
        Some("+Speed")
    );
}
