use poe2_price_core::trade::{parse_listing_json, parse_listing_json_with_stats};
use poe2_price_core::{
    build_query, filter_listing_pool, filters_loosened_vs_live, listing_matches_filter,
    parse_item_text, FilterRow, NinjaPrices, SearchConfig, SearchMode, SearchResult, StatDb,
    TradeClient, CACHE_TTL_LONG,
};
use serde_json::{json, Value};

const CHARM: &str = "implicit.stat_1416292992";
const LIFE: &str = "explicit.stat_3299347043";
const MANA: &str = "explicit.stat_1050105434";
const PSEUDO_LIFE: &str = "pseudo.pseudo_total_life";
const PSEUDO_MANA: &str = "pseudo.pseudo_total_mana";

fn row(id: &str, min: f64, max: f64) -> FilterRow {
    FilterRow {
        stat_id: id.into(),
        label: String::new(),
        value: min,
        min: Some(min),
        max: Some(max),
        option: None,
        enabled: true,
        kind: id.split_once('.').unwrap().0.into(),
        affix_tag: None,
        extra_stats: Vec::new(),
        mod_name: None,
        inverted: false,
        roll_bounds: None,
        alt_ids: Vec::new(),
    }
}

fn belt(roll_life: u32, roll_mana: u32, charm_slots: u32) -> Value {
    json!({
        "id": "test-belt",
        "listing": { "price": { "amount": 10, "currency": "exalted" }, "fee": 100 },
        "item": {
            "typeLine": "Utility Belt",
            "implicitMods": ["12% increased Charm Charges gained", format!("Has {charm_slots} Charm Slots")],
            "explicitMods": [
                "+23 to Armour",
                format!("+{roll_life} to maximum Life"),
                format!("+{roll_mana} to maximum Mana"),
            ],
            "extended": {
                "hashes": {
                    "implicit": [[CHARM, [0]]],
                    "explicit": [[LIFE, [0]], [MANA, [1]], ["explicit.unknown", [2]]]
                },
                "mods": {
                    "implicit": [{ "tier": "S1" }],
                    "explicit": [{ "tier": "P1" }, { "tier": "P2" }, { "tier": "P3" }],
                }
            }
        }
    })
}

#[test]
fn legacy_hashes_use_display_templates_instead_of_affix_offsets() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let ninja = NinjaPrices::default();
    let filters = [
        row(CHARM, 2.0, 2.0),
        row(LIFE, 140.0, 159.0),
        row(MANA, 90.0, 104.0),
    ];
    let rolls = [
        (155, 94),
        (149, 96),
        (152, 102),
        (142, 91),
        (150, 102),
        (147, 97),
        (155, 99),
        (140, 91),
        (152, 94),
        (153, 95),
    ];
    let pool: Vec<_> = rolls
        .into_iter()
        .map(|(life, mana)| {
            parse_listing_json_with_stats(&belt(life, mana, 2), &ninja, &stats).unwrap()
        })
        .collect();
    assert_eq!(filter_listing_pool(&pool, &filters, false).len(), 10);
    for (life, mana, slots) in [
        (139, 94, 2),
        (160, 94, 2),
        (155, 89, 2),
        (155, 105, 2),
        (155, 94, 3),
    ] {
        let listing =
            parse_listing_json_with_stats(&belt(life, mana, slots), &ninja, &stats).unwrap();
        assert!(filter_listing_pool(&[listing], &filters, false).is_empty());
    }
    assert!(pool[0].stat_ids.iter().any(|id| id == "explicit.unknown"));
    assert!(!listing_matches_filter(
        &pool[0],
        &row("explicit.unknown", 1.0, 1000.0)
    ));
    assert!(!listing_matches_filter(
        &pool[0],
        &row("explicit.stat_1416292992", 2.0, 2.0)
    ));

    let no_stats = parse_listing_json(&belt(155, 94, 2), &ninja).unwrap();
    assert!(filter_listing_pool(&[no_stats], &filters, false).is_empty());
}

#[test]
fn hashless_trade_lists_match_boot_and_ring_filters() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let ninja = NinjaPrices::default();
    for (base, mods, filters) in [
        (
            "Elaborate Sandals",
            json!([
                "30% increased Movement Speed",
                "22.7 Life Regeneration per second"
            ]),
            [
                row("explicit.stat_2250533757", 30.0, 34.0),
                row("explicit.stat_3325883026", 18.0, 30.0),
            ],
        ),
        (
            "Pearl Ring",
            json!([{"description": "+126 to maximum Life"}, "Adds 6 to 10 Physical Damage to Attacks"]),
            [
                row(LIFE, 120.0, 130.0),
                row("explicit.stat_3032590688", 8.0, 8.0),
            ],
        ),
    ] {
        let listing = parse_listing_json_with_stats(
            &json!({
                "listing": { "price": { "amount": 1, "currency": "exalted" } },
                "item": { "typeLine": base, "explicitMods": mods }
            }),
            &ninja,
            &stats,
        )
        .unwrap();
        assert_eq!(
            filter_listing_pool(std::slice::from_ref(&listing), &filters, false).len(),
            1
        );
        assert!(filters
            .iter()
            .all(|filter| listing.stat_ids.contains(&filter.stat_id)));
        let wrong_roll = row(&filters[0].stat_id, 200.0, 300.0);
        assert!(!listing_matches_filter(&listing, &wrong_roll));
    }
}

#[test]
fn hashless_rolls_require_one_id_and_one_line_in_the_modifier_group() {
    let stats = StatDb::from_json_str(
        r##"{"result":[{"entries":[
        {"id":"explicit.local","text":"#% increased Attack Speed (Local)","type":"explicit"},
        {"id":"explicit.global","text":"#% increased Attack Speed (Global)","type":"explicit"},
        {"id":"implicit.speed","text":"#% increased Attack Speed","type":"implicit"},
        {"id":"explicit.stat_3299347043","text":"# to maximum Life","type":"explicit"}
    ]}]}"##,
    )
    .unwrap();
    let listing = parse_listing_json_with_stats(&json!({
        "listing": { "price": { "amount": 1, "currency": "exalted" } },
        "item": {
            "implicitMods": ["12% increased Attack Speed"],
            "explicitMods": ["16% increased Attack Speed", "+126 to maximum Life", "+45 to maximum Life"]
        }
    }), &NinjaPrices::default(), &stats).unwrap();
    assert!(listing_matches_filter(
        &listing,
        &row("implicit.speed", 12.0, 12.0)
    ));
    for id in ["explicit.local", "explicit.global", LIFE] {
        assert!(!listing.stat_ids.iter().any(|known| known == id));
    }
}

#[test]
fn keyed_magnitudes_win_and_inline_hash_identifies_its_display_line() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let ninja = NinjaPrices::default();
    let mut entry = belt(155, 94, 2);
    entry["item"]["explicitMods"] = json!([
        "+80 to maximum Mana",
        { "hash": MANA, "description": "+94 to maximum Mana" },
        { "hash": LIFE, "description": "+155 to maximum Life" },
    ]);
    entry["item"]["extended"]["hashes"]["explicit"] = Value::Null;
    entry["item"]["extended"]["mods"]["explicit"] = json!([
        { "magnitudes": [{ "hash": LIFE, "min": "143", "max": 147 }] },
        { "magnitudes": [{ "hash": LIFE, "min": 5 }] },
    ]);
    let listing = parse_listing_json_with_stats(&entry, &ninja, &stats).unwrap();
    assert!(listing_matches_filter(&listing, &row(LIFE, 150.0, 150.0)));
    assert!(!listing_matches_filter(&listing, &row(LIFE, 155.0, 155.0)));
    assert!(listing_matches_filter(&listing, &row(MANA, 94.0, 94.0)));

    entry["item"]["explicitMods"][1] = json!("+94 to maximum Mana");
    entry["item"]["extended"]["hashes"]["explicit"] = json!([[MANA, [0]]]);
    let ambiguous = parse_listing_json_with_stats(&entry, &ninja, &stats).unwrap();
    assert!(!listing_matches_filter(&ambiguous, &row(MANA, 1.0, 1000.0)));
}

#[test]
fn wearable_explicit_rolls_can_match_equivalent_affix_categories() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let item = parse_item_text(
        "Item Class: Belts\nRarity: Rare\nTest\nUtility Belt\n--------\nItem Level: 80\n--------\n{ Fractured Prefix Modifier \"Vigorous\" (Tier: 3) }\n+150(140-159) to maximum Life\n{ Prefix Modifier \"Saturated\" (Tier: 3) }\n+94(90-104) to maximum Mana\n--------\nFractured Item",
    )
    .unwrap();
    let (_, rows) = build_query(
        &item,
        &stats,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let live_life = rows.iter().find(|row| row.stat_id == LIFE).unwrap();
    assert!(live_life.enabled);
    let ninja = NinjaPrices::default();
    let parse_mods = |mods| {
        parse_listing_json_with_stats(
            &json!({
                "listing": { "price": { "amount": 1, "currency": "exalted" } },
                "item": mods,
            }),
            &ninja,
            &stats,
        )
        .unwrap()
    };
    for (field, prefix) in [
        ("fracturedMods", "fractured"),
        ("craftedMods", "crafted"),
        ("desecratedMods", "desecrated"),
    ] {
        let id = format!("{prefix}.stat_3299347043");
        let component = json!({ "hash": id, "description": "+150 to maximum Life" });
        let aliased = parse_mods(json!({ field: [component.clone()] }));
        assert!(listing_matches_filter(&aliased, &row(&id, 150.0, 150.0)));
        assert!(listing_matches_filter(&aliased, live_life));
        assert!(!listing_matches_filter(&aliased, &row(LIFE, 151.0, 151.0)));

        let exact = json!({ "hash": LIFE, "description": "+100 to maximum Life" });
        let both = parse_mods(json!({ field: [component], "explicitMods": [exact.clone()] }));
        assert!(listing_matches_filter(&both, &row(LIFE, 100.0, 100.0)));
        assert!(!listing_matches_filter(&both, &row(LIFE, 150.0, 150.0)));
        let explicit_only = parse_mods(json!({ "explicitMods": [exact] }));
        assert!(!listing_matches_filter(
            &explicit_only,
            &row(&id, 1.0, 200.0)
        ));
    }

    for (field, id) in [
        ("implicitMods", "implicit.stat_3299347043"),
        ("runeMods", "rune.stat_3299347043"),
    ] {
        let wrong_domain = parse_mods(json!({
            field: [{ "hash": id, "description": "+150 to maximum Life" }],
        }));
        assert!(listing_matches_filter(
            &wrong_domain,
            &row(id, 150.0, 150.0)
        ));
        assert!(!listing_matches_filter(&wrong_domain, live_life));
    }
}

#[test]
fn unbounded_stat_filters_can_use_exact_hash_presence() {
    const LEGACY: &str = "explicit.variant|legacy";
    let listing = parse_listing_json(
        &json!({
            "listing": { "price": { "amount": 1, "currency": "exalted" } },
            "item": { "explicitMods": [{ "hash": LEGACY, "description": "Legacy" }] },
        }),
        &NinjaPrices::default(),
    )
    .unwrap();
    assert!(listing.stat_values.iter().all(|(id, _)| id != LEGACY));
    let mut filter = row(LEGACY, 0.0, 1.0);
    assert!(!listing_matches_filter(&listing, &filter));
    filter.min = None;
    assert!(!listing_matches_filter(&listing, &filter));
    filter.max = None;
    assert!(listing_matches_filter(&listing, &filter));
    filter.option = Some(json!("legacy"));
    assert!(!listing_matches_filter(&listing, &filter));
    filter.option = None;
    filter.stat_id = "explicit.variant|other".into();
    assert!(!listing_matches_filter(&listing, &filter));
    filter.stat_id = "explicit.variant".into();
    assert!(!listing_matches_filter(&listing, &filter));
    filter.alt_ids.push(LEGACY.into());
    assert!(listing_matches_filter(&listing, &filter));
}

#[test]
fn local_life_and_mana_use_the_query_totals_and_filter_nonplayer_bonuses() {
    let stats = StatDb::from_json_str(include_str!("fixtures/stats.json")).unwrap();
    let mods = [
        "+145 to maximum Life",
        "+96 to maximum Mana",
        "+20 to Strength and Intelligence",
        "+5 to all Attributes",
        "Minions have +100 to maximum Life",
        "Allies in your Presence have +100 to maximum Mana",
        "Companions have +100 to Strength and Intelligence",
    ];
    let raw = format!(
        "Item Class: Belts\nRarity: Rare\nTest\nUtility Belt\n--------\nItem Level: 80\n--------\n{}",
        mods.join("\n")
    );
    let item = parse_item_text(&raw).unwrap();
    let (_, rows) = build_query(
        &item,
        &stats,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let mut entry = belt(145, 96, 2);
    entry["item"]["explicitMods"] = json!(mods);
    let listing = parse_listing_json_with_stats(&entry, &NinjaPrices::default(), &stats).unwrap();
    for (id, expected) in [(PSEUDO_LIFE, 195.0), (PSEUDO_MANA, 146.0)] {
        let query_row = rows.iter().find(|row| row.stat_id == id).unwrap();
        assert_eq!(query_row.value, expected);
        assert!(listing_matches_filter(&listing, query_row));
        assert!(listing_matches_filter(
            &listing,
            &row(id, expected, expected)
        ));
        assert!(!listing_matches_filter(
            &listing,
            &row(id, expected + 1.0, expected + 1.0)
        ));
    }
}

#[test]
fn inverted_filters_match_and_detect_loosening_in_trade_units() {
    let stats = StatDb::from_json_str(
        r##"{"result":[{"entries":[
        {"id":"explicit.cost","text":"#% increased Mana Cost of Skills","type":"explicit"}
    ]}]}"##,
    )
    .unwrap();
    let item = parse_item_text(
        "Item Class: Amulets\nRarity: Rare\nTest\nGold Amulet\n--------\nItem Level: 80\n--------\n25% reduced Mana Cost of Skills"
    ).unwrap();
    let cfg = SearchConfig::default();
    let (query, rows) = build_query(&item, &stats, SearchMode::Standard, &cfg, None);
    let live = rows
        .iter()
        .find(|row| row.stat_id == "explicit.cost")
        .unwrap();
    assert!(live.inverted);
    assert_eq!(
        query["query"]["stats"][0]["filters"][0]["value"]["max"],
        json!(live.min.unwrap())
    );
    assert!(query["query"]["stats"][0]["filters"][0]["value"]
        .get("min")
        .is_none());
    let parse_cost = |reduction| {
        parse_listing_json_with_stats(
            &json!({
                "listing": { "price": { "amount": 1, "currency": "exalted" } },
                "item": {
                    "explicitMods": [{
                        "hash": "explicit.cost",
                        "description": format!("{reduction}% reduced Mana Cost of Skills")
                    }]
                }
            }),
            &NinjaPrices::default(),
            &stats,
        )
        .unwrap()
    };
    assert!(listing_matches_filter(&parse_cost(25), live));
    assert!(!listing_matches_filter(&parse_cost(10), live));
    let mut looser = live.clone();
    looser.min = live.min.map(|min| min + 1.0);
    assert!(filters_loosened_vs_live(
        std::slice::from_ref(live),
        &[looser]
    ));
    let mut tighter = live.clone();
    tighter.min = live.min.map(|min| min - 1.0);
    assert!(!filters_loosened_vs_live(
        std::slice::from_ref(live),
        &[tighter]
    ));
}

#[test]
fn unversioned_listing_values_are_discarded_while_search_ids_are_retained() {
    let dir = std::env::temp_dir().join(format!(
        "poe2-legacy-listing-cache-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let client = TradeClient::with_options(Some(dir.clone()), None).unwrap();
    let query = json!({ "query": { "type": "Utility Belt" } });
    client.cache_search_result_with_ttl(
        "test",
        &query,
        SearchResult {
            id: "search".into(),
            total: 1,
            ids: vec!["test-belt".into()],
            inexact: false,
        },
        CACHE_TTL_LONG,
    );
    let mut listing = parse_listing_json(&belt(155, 94, 2), &NinjaPrices::default()).unwrap();
    listing.stat_values.push((LIFE.into(), 23.0));
    client.cache_listings_with_ttl(&[listing], CACHE_TTL_LONG);
    let cache_path = dir.join("trade_cache.json");
    let mut cache: Value = serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
    assert!(cache
        .as_object_mut()
        .unwrap()
        .remove("listing_version")
        .is_some());
    std::fs::write(&cache_path, serde_json::to_vec(&cache).unwrap()).unwrap();

    let restored = TradeClient::with_options(Some(dir.clone()), None).unwrap();
    assert_eq!(
        restored.get_cached_search("test", &query).unwrap().ids,
        ["test-belt"]
    );
    assert!(restored.get_cached_listing("test-belt").is_none());
    std::fs::remove_file(cache_path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
