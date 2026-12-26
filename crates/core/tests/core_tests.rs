use chrono::{Duration, Utc};
use poe2_price_core::{
    build_query, classify_item, count_distinct_priced_sellers, estimate, filter_listing_pool,
    format_price, has_dual_preset, is_magic_or_normal_crafting_base, parse_item_text,
    parse_item_text_with_bases, triage_item, BuyoutKind, Confidence, FilterRow, ItemRoute,
    ItemSummary, Listing, ListingSample, ModKind, NinjaPrices, PriceEngine, Rarity, RateLimiter,
    SearchConfig, SearchMode, SellerStatus, StatDb, TriageBadge,
};

fn load_fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{}", env!("CARGO_MANIFEST_DIR"), name);
    std::fs::read_to_string(path).expect("fixture missing")
}

fn load_stats_db() -> StatDb {
    let raw = load_fixture("stats.json");
    StatDb::from_json_str(&raw).expect("failed to parse stats.json fixture")
}

#[test]
fn parse_rare_bow_advanced() {
    let raw = load_fixture("rare_bow_advanced.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    assert_eq!(item.item_class, "Bows");
    assert_eq!(item.rarity, Rarity::Rare);
    assert_eq!(item.name.as_deref(), Some("Demon Volley"));
    assert_eq!(item.base_type, "Dualstring Bow");
    assert_eq!(item.ilvl, Some(34));
    assert_eq!(item.quality, Some(20));
    assert_eq!(item.sockets, 2);

    let wp = item.weapon_props.as_ref().expect("weapon props missing");
    assert_eq!(wp.phys_min, Some(40.0));
    assert_eq!(wp.phys_max, Some(75.0));
    assert_eq!(wp.ele_ranges, vec![(12.0, 24.0)]);
    assert_eq!(wp.aps, Some(1.15));
    assert_eq!(wp.crit_chance, Some(5.0));

    let implicits: Vec<_> = item
        .mods
        .iter()
        .filter(|m| m.kind == ModKind::Implicit)
        .collect();
    let explicits: Vec<_> = item
        .mods
        .iter()
        .filter(|m| m.kind == ModKind::Explicit)
        .collect();
    assert_eq!(
        implicits.len(),
        1,
        "expected 1 implicit, got {:?}",
        implicits
    );
    assert_eq!(
        explicits.len(),
        6,
        "expected 6 explicits, got {:?}",
        explicits
    );

    let phys = explicits
        .iter()
        .find(|m| m.text.contains("Physical Damage"))
        .unwrap();
    assert_eq!(phys.text, "19% increased Physical Damage");
    assert_eq!(phys.tier, Some(6));
    assert_eq!(phys.values, vec![19.0]);
    assert_eq!(phys.ranges, vec![(15.0, 19.0)]);

    let dex = explicits
        .iter()
        .find(|m| m.text.contains("Dexterity"))
        .unwrap();
    assert_eq!(dex.text, "+17 to Dexterity");
    assert_eq!(dex.tier, Some(7));
    assert_eq!(dex.ranges, vec![(13.0, 17.0)]);
}

#[test]
fn parse_rare_ring_plain() {
    let raw = load_fixture("rare_ring_plain.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    assert_eq!(item.item_class, "Rings");
    assert_eq!(item.rarity, Rarity::Rare);
    assert_eq!(item.name.as_deref(), Some("Viper Loop"));
    assert_eq!(item.base_type, "Ruby Ring");
    assert_eq!(item.ilvl, Some(68));
    assert_eq!(
        item.mods
            .iter()
            .filter(|m| m.kind == ModKind::Implicit)
            .count(),
        1
    );
    assert_eq!(
        item.mods
            .iter()
            .filter(|m| m.kind == ModKind::Explicit)
            .count(),
        5
    );
}

#[test]
fn parse_unique_item() {
    let raw = load_fixture("unique_item.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    assert_eq!(item.rarity, Rarity::Unique);
    assert_eq!(item.name.as_deref(), Some("Astramentis"));
    assert_eq!(item.base_type, "Stellar Amulet");
    assert!(!item.corrupted);
    assert!(item.mods.iter().any(|m| m.text == "+95 to all Attributes"));
    // Flavour text should be ignored.
    assert!(!item.mods.iter().any(|m| m.text.contains("stars remain")));
}

#[test]
fn parse_magic_item_base_resolution() {
    let raw = load_fixture("magic_item.txt");
    let known_bases = vec![
        "Short Bow".to_string(),
        "Bow".to_string(),
        "Dualstring Bow".to_string(),
        "Gemini Bow".to_string(),
    ];
    let item = parse_item_text_with_bases(&raw, &known_bases).expect("parse failed");

    assert_eq!(item.rarity, Rarity::Magic);
    assert_eq!(item.base_type, "Dualstring Bow");
    assert_eq!(
        item.name.as_deref(),
        Some("Heavy Dualstring Bow of the Fox")
    );
}

#[test]
fn parse_currency_stack() {
    let raw = load_fixture("currency_stack.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    assert_eq!(item.rarity, Rarity::Currency);
    assert_eq!(item.base_type, "Exalted Orb");
    assert_eq!(item.stack_size, Some((1234, 5000)));
    assert_eq!(item.stack_count(), 1234);
    assert!(item.is_ninja_candidate());
}

#[test]
fn parse_unidentified_rare() {
    let raw = load_fixture("unidentified_rare.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    assert_eq!(item.rarity, Rarity::Rare);
    assert!(item.unidentified);
    assert_eq!(item.ilvl, Some(80));
    assert_eq!(
        item.armour_props.as_ref().unwrap().energy_shield,
        Some(310.0)
    );
}

#[test]
fn parse_gem() {
    let raw = load_fixture("gem.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    assert_eq!(item.rarity, Rarity::Gem);
    assert_eq!(item.base_type, "Spark");
    assert_eq!(item.gem_level, Some(15));
    assert!(item.is_ninja_candidate());
}

#[test]
fn parse_garbage_never_panics() {
    let raw = load_fixture("garbage.txt");
    let _ = parse_item_text(&raw);
    let _ = parse_item_text("");
    let _ = parse_item_text("--------\n--------\n");
}

#[test]
fn stat_matching_against_fixture_stats() {
    let db = load_stats_db();
    let raw = load_fixture("rare_bow_advanced.txt");
    let item = parse_item_text(&raw).expect("parse failed");

    let find_mod = |needle: &str| {
        item.mods
            .iter()
            .find(|m| m.text.contains(needle))
            .expect("mod not found")
    };

    let phys = db
        .match_mod(find_mod("increased Physical Damage"), &item.item_class)
        .expect("phys stat missing");
    assert_eq!(phys.id, "explicit.stat_1509134228");
    assert_eq!(phys.values, vec![19.0]);

    let dex = db
        .match_mod(find_mod("to Dexterity"), &item.item_class)
        .expect("dex stat missing");
    assert_eq!(dex.id, "explicit.stat_3261801346");
    assert_eq!(dex.values, vec![17.0]);

    let attr_req = db
        .match_mod(find_mod("reduced Attribute Requirements"), &item.item_class)
        .expect("attr req stat missing");
    assert_eq!(attr_req.id, "explicit.stat_3639275092");
    assert_eq!(attr_req.values, vec![-15.0]);

    let life_hit = db
        .match_mod(find_mod("Life per Enemy Hit"), &item.item_class)
        .expect("life per hit stat missing");
    assert_eq!(life_hit.id, "explicit.stat_821021828");
    assert_eq!(life_hit.values, vec![2.0]);
}

#[test]
fn pseudo_totals_ring() {
    let db = load_stats_db();
    let raw = load_fixture("rare_ring_plain.txt");
    let item = parse_item_text(&raw).expect("parse failed");
    let totals = db.pseudo_totals(&item);

    let ele_id = db
        .pseudo
        .total_ele_res
        .as_ref()
        .expect("ele res pseudo id missing");
    // 28 fire + 35 cold + 29 lightning + (14 * 3 all ele) = 134
    assert_eq!(totals.get(ele_id).copied(), Some(134.0));

    let life_id = db.pseudo.life.as_ref().expect("life pseudo id missing");
    assert_eq!(totals.get(life_id).copied(), Some(62.0));
}

#[test]
fn query_builder_three_modes() {
    let db = load_stats_db();
    let raw = load_fixture("rare_bow_advanced.txt");
    let item = parse_item_text(&raw).expect("parse failed");
    let cfg = SearchConfig::default();

    // Standard: WearableRare searches by category (not exact base), junk excluded.
    let (std_q, std_rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);
    assert!(std_q["query"].get("type").is_none());
    assert_eq!(
        std_q["query"]["filters"]["type_filters"]["filters"]["category"]["option"],
        "weapon.bow"
    );
    assert!(std_rows
        .iter()
        .any(|r| r.label.contains("reduced Attribute Requirements") && !r.enabled));
    assert!(std_rows
        .iter()
        .any(|r| r.label.contains("Life per Enemy Hit") && !r.enabled));

    // Narrow: exact type, all mods enabled (including junk), quality/sockets/equipment filters included.
    let (nar_q, nar_rows) = build_query(&item, &db, SearchMode::Narrow, &cfg, None);
    assert_eq!(nar_q["query"]["type"], "Dualstring Bow");
    assert!(nar_rows.iter().all(|r| r.enabled));
    assert_eq!(
        nar_q["query"]["filters"]["type_filters"]["filters"]["quality"]["min"],
        20
    );
    assert_eq!(
        nar_q["query"]["filters"]["equipment_filters"]["filters"]["rune_sockets"]["min"],
        2
    );
    assert!(
        nar_q["query"]["filters"]["equipment_filters"]["filters"]["pdps"]["min"]
            .as_f64()
            .is_some()
    );

    // Broad: category instead of exact type, "count" group with max(1, n-1) and <= 4 stat rows enabled, plus DPS filter.
    let (brd_q, brd_rows) = build_query(&item, &db, SearchMode::Broad, &cfg, None);
    assert!(brd_q["query"].get("type").is_none());
    assert_eq!(
        brd_q["query"]["filters"]["type_filters"]["filters"]["category"]["option"],
        "weapon.bow"
    );
    assert!(
        brd_q["query"]["filters"]["equipment_filters"]["filters"]["pdps"]["min"]
            .as_f64()
            .is_some()
    );
    let enabled_count = brd_rows
        .iter()
        .filter(|r| r.enabled && r.kind != "equip")
        .count();
    assert!((1..=4).contains(&enabled_count));
    if enabled_count >= 2 {
        assert_eq!(brd_q["query"]["stats"][0]["type"], "count");
        assert_eq!(
            brd_q["query"]["stats"][0]["value"]["min"],
            enabled_count - 1
        );
    }
}

#[test]
fn estimator_dedup_anti_bait_and_time_decay() {
    let now = Utc::now();
    let samples = vec![
        // Price-fixer account with 3 bait listings
        ListingSample {
            price_ex: Some(0.5),
            indexed: Some(now),
            account: "fixer".into(),
            buyout_kind: BuyoutKind::WhisperBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(1.0),
            indexed: Some(now),
            account: "fixer".into(),
            buyout_kind: BuyoutKind::WhisperBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(2.0),
            indexed: Some(now),
            account: "Fixer".into(),
            buyout_kind: BuyoutKind::WhisperBuyout,
            similarity_weight: 1.0,
        },
        // Another suspiciously low bait listing
        ListingSample {
            price_ex: Some(1.0),
            indexed: Some(now),
            account: "bait2".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 1.0,
        },
        // 10 real recent listings around 10-14 ex
        ListingSample {
            price_ex: Some(10.0),
            indexed: Some(now - Duration::hours(1)),
            account: "a1".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(10.0),
            indexed: Some(now - Duration::hours(2)),
            account: "a2".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(11.0),
            indexed: Some(now - Duration::hours(3)),
            account: "a3".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(11.0),
            indexed: Some(now - Duration::hours(4)),
            account: "a4".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(12.0),
            indexed: Some(now - Duration::hours(5)),
            account: "a5".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(12.0),
            indexed: Some(now - Duration::hours(6)),
            account: "a6".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(13.0),
            indexed: Some(now - Duration::hours(7)),
            account: "a7".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(13.0),
            indexed: Some(now - Duration::hours(8)),
            account: "a8".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(14.0),
            indexed: Some(now - Duration::hours(9)),
            account: "a9".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(14.0),
            indexed: Some(now - Duration::hours(10)),
            account: "a10".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        // Stale overpriced listing (>5 days old)
        ListingSample {
            price_ex: Some(50.0),
            indexed: Some(now - Duration::days(6)),
            account: "old1".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 1.0,
        },
        // Unpriced listing
        ListingSample {
            price_ex: None,
            indexed: Some(now),
            account: "noprice".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 1.0,
        },
    ];

    let est = estimate(&samples, now);
    assert_eq!(est.n_raw, samples.len());
    assert_eq!(est.n_used, 11); // 10 real + 1 old; fixer/bait2 removed!
    assert!(est.quick_sell_ex >= 9.5 && est.quick_sell_ex <= 11.5);
    assert!(est.fair_low_ex >= 10.0 && est.fair_low_ex <= 12.0);
    assert!(est.list_price_ex >= 11.0 && est.list_price_ex <= 13.0);
    assert!(est.high_ex >= 12.5 && est.high_ex <= 15.0);
    assert_eq!(est.confidence, Confidence::High);
    assert!(est.confidence_pct >= 70);
    assert_eq!(est.stale_count, 1);
    assert!(est.notes.iter().any(|n| n.contains("suspicious low")));
}

#[test]
fn estimator_edge_cases_and_format() {
    let now = Utc::now();
    let empty = estimate(&[], now);
    assert_eq!(empty.confidence, Confidence::None);
    assert_eq!(empty.n_used, 0);

    let one = estimate(
        &[ListingSample {
            price_ex: Some(5.0),
            indexed: Some(now),
            account: "solo".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        }],
        now,
    );
    assert_eq!(one.confidence, Confidence::Low);
    assert_eq!(one.list_price_ex, 5.0);

    assert_eq!(format_price(300.0, Some(300.0)), "1.0 div (300 ex)");
    assert_eq!(format_price(5.5, Some(300.0)), "5.5 ex");
    assert_eq!(format_price(60.0, Some(300.0)), "60 ex (0.20 div)");
}

#[test]
fn instant_predictor_cold_start_and_speed() {
    use poe2_price_core::{
        KnnPredictor, NinjaPrices, PriceEngine, PriceSource, PriceThresholds, TradeClient,
    };
    use std::sync::Arc;

    let db = load_stats_db();
    let mut ninja = NinjaPrices::empty("TestLeague");
    ninja.divine_in_ex = Some(300.0);
    ninja.by_name.insert("divine orb".to_string(), 300.0);

    let tmp_obs = std::env::temp_dir().join("poe2_test_cold_obs.jsonl");
    let _ = std::fs::remove_file(&tmp_obs);
    let knn = KnnPredictor::load(tmp_obs.clone());
    let trade = Arc::new(TradeClient::new().expect("trade client"));
    let engine = PriceEngine::new(
        trade,
        db,
        ninja,
        knn,
        "TestLeague".to_string(),
        SearchConfig::default(),
        PriceThresholds::default(),
        20,
        std::env::temp_dir(),
    );

    let bow = parse_item_text(&load_fixture("rare_bow_advanced.txt")).unwrap();
    let ring = parse_item_text(&load_fixture("rare_ring_plain.txt")).unwrap();
    let div = parse_item_text(&load_fixture("divine_orb.txt")).unwrap();

    let t0 = std::time::Instant::now();
    let bow_res = engine.predict_instant(&bow, SearchMode::Standard);
    let ring_res = engine.predict_instant(&ring, SearchMode::Standard);
    let div_res = engine.predict_instant(&div, SearchMode::Standard);
    let elapsed_ms = t0.elapsed().as_millis();

    assert!(
        elapsed_ms < 250,
        "instant predict too slow: {}ms",
        elapsed_ms
    );
    assert_eq!(bow_res.source, PriceSource::LocalModel);
    assert!(bow_res.estimate.list_price_ex > 0.0);
    assert_eq!(ring_res.source, PriceSource::LocalModel);
    assert!(
        ring_res.estimate.list_price_ex > 5.0,
        "high-res life ring should price > 5 ex, got {}",
        ring_res.estimate.list_price_ex
    );
    assert_eq!(div_res.source, PriceSource::Ninja);
    assert_eq!(div_res.estimate.list_price_ex, 300.0);

    let _ = std::fs::remove_file(&tmp_obs);
}

#[test]
fn instant_predictor_learns_from_observations() {
    use poe2_price_core::{extract_item_features, KnnPredictor, Observation};

    let db = load_stats_db();
    let tmp_dir = std::env::temp_dir().join(format!("poe2_trend_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let obs_path = tmp_dir.join("observations.jsonl");
    let _ = std::fs::remove_file(&obs_path);

    let mut pred = KnnPredictor::load(obs_path);
    let ring = parse_item_text(&load_fixture("rare_ring_plain.txt")).unwrap();
    let (ring_stats, ring_pseudos) = extract_item_features(&ring, &db);
    let now = Utc::now();

    // Seed 12 similar rare rings around ~45 ex + 6 Astramentis uniques around ~1200 ex.
    let mut obs = Vec::new();
    for i in 0..12 {
        obs.push(Observation {
            listing_key: Some(i),
            seller_key: Some(i),
            league: "TestLeague".to_string(),
            item_class: "Rings".to_string(),
            base_type: "Ruby Ring".to_string(),
            rarity: Rarity::Rare,
            ilvl: Some(70),
            stats: ring_stats.clone(),
            price_ex: 40.0 + i as f64,
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
    }
    for i in 0..6 {
        obs.push(Observation {
            listing_key: Some(12 + i),
            seller_key: Some(12 + i),
            league: "TestLeague".to_string(),
            item_class: "Amulets".to_string(),
            base_type: "Stellar Amulet".to_string(),
            rarity: Rarity::Unique,
            ilvl: Some(75),
            stats: vec![],
            price_ex: 1180.0 + (i as f64 * 10.0),
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: Some("Astramentis".to_string()),
        });
    }
    pred.record(obs);

    let (ring_est, ring_src) =
        pred.predict_instant_gear(&ring, &ring_stats, &ring_pseudos, "TestLeague", Some(300.0));
    assert!(
        ring_src.contains("Local Trend"),
        "unexpected source: {}",
        ring_src
    );
    assert!(
        ring_est.list_price_ex >= 35.0 && ring_est.list_price_ex <= 55.0,
        "got {}",
        ring_est.list_price_ex
    );
    assert_eq!(ring_est.confidence, Confidence::High);

    let unique = parse_item_text(&load_fixture("unique_item.txt")).unwrap();
    let (u_est, u_src) =
        pred.predict_instant_gear(&unique, &[], &Default::default(), "TestLeague", Some(300.0));
    assert_eq!(u_src, "Local unique trend");
    assert!(
        u_est.list_price_ex >= 1170.0 && u_est.list_price_ex <= 1250.0,
        "got {}",
        u_est.list_price_ex
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn ridge_regression_learns_multiplicative_pricing() {
    use poe2_price_core::{KnnPredictor, Observation};

    let tmp_dir = std::env::temp_dir().join(format!("poe2_ridge_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let obs_path = tmp_dir.join("observations.jsonl");
    let _ = std::fs::remove_file(&obs_path);

    let mut pred = KnnPredictor::load(obs_path);
    let now = Utc::now();
    let mut obs = Vec::new();
    // 15 cheap low-life rings (~1.5 ex) and 15 high-life/res rings (~40-60 ex).
    for i in 0..15 {
        obs.push(Observation {
            listing_key: None,
            seller_key: None,
            league: "TestLeague".to_string(),
            item_class: "Rings".to_string(),
            base_type: "Iron Ring".to_string(),
            rarity: Rarity::Rare,
            ilvl: Some(50),
            stats: vec![
                ("explicit.life".to_string(), 15.0 + i as f64),
                ("explicit.fire".to_string(), 10.0),
            ],
            price_ex: 1.0 + (i as f64 * 0.1),
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
        obs.push(Observation {
            listing_key: None,
            seller_key: None,
            league: "TestLeague".to_string(),
            item_class: "Rings".to_string(),
            base_type: "Ruby Ring".to_string(),
            rarity: Rarity::Rare,
            ilvl: Some(80),
            stats: vec![
                ("explicit.life".to_string(), 95.0 + i as f64),
                ("explicit.fire".to_string(), 42.0),
            ],
            price_ex: 40.0 + (i as f64 * 1.5),
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
    }
    pred.record(obs);

    let trend = pred
        .model
        .class_baselines
        .get("testleague::rings")
        .expect("rings trend built");
    let low = trend
        .predict_ridge_ex(
            "Iron Ring",
            &[
                ("explicit.life".to_string(), 18.0),
                ("explicit.fire".to_string(), 10.0),
            ],
        )
        .expect("low pred");
    let high = trend
        .predict_ridge_ex(
            "Ruby Ring",
            &[
                ("explicit.life".to_string(), 105.0),
                ("explicit.fire".to_string(), 42.0),
            ],
        )
        .expect("high pred");
    assert!(
        high > low * 5.0,
        "expected high-stat ring ({}) >> low-stat ring ({})",
        high,
        low
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn magic_plate_belt_crafting_base_ee2_query() {
    let mut db = load_stats_db();
    db.base_types = vec!["Plate Belt".to_string()];
    let raw = "\u{feff}Item Class: Belts\nRarity: Magic\nExciting Plate Belt of Corundum Skin\n--------\nRequires: Level 50\n--------\nItem Level: 80\n--------\n{ Implicit Modifier — Armour }\n+161(140-180) to Armour\n{ Implicit Modifier — Charm }\nHas 2(1-2) Charm Slots\n--------\n{ Prefix Modifier \"Exciting\" (Tier: 3) — Mana }\n26(23-28)% increased Flask Mana Recovery rate\n{ Suffix Modifier \"of Corundum Skin\" (Tier: 2) }\n+209(207-253) to Stun Threshold\n";
    let item = parse_item_text_with_bases(raw, &db.base_types).expect("parse failed");
    assert_eq!(item.item_class, "Belts");
    assert_eq!(item.rarity, Rarity::Magic);
    assert_eq!(item.base_type, "Plate Belt");
    assert_eq!(item.ilvl, Some(80));
    assert!(is_magic_or_normal_crafting_base(&item));

    let cfg = SearchConfig::default();
    let (q, rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);

    assert_eq!(q["query"]["status"]["option"], "securable");
    assert_eq!(q["query"]["type"], "Plate Belt");
    assert_eq!(
        q["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"],
        "magic"
    );
    assert_eq!(
        q["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"],
        80
    );
    assert_eq!(
        q["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"],
        "false"
    );
    assert_eq!(
        q["query"]["filters"]["misc_filters"]["filters"]["mirrored"]["option"],
        "false"
    );
    assert!(q["query"]["filters"]["trade_filters"]["filters"]
        .get("collapse")
        .is_none());

    let charm = rows
        .iter()
        .find(|r| r.stat_id == "implicit.stat_1416292992")
        .expect("charm slot implicit missing");
    assert!(charm.enabled);
    assert_eq!(charm.min, Some(2.0));

    let stun = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_915769802")
        .expect("stun threshold explicit missing");
    assert!(stun.enabled);
    assert_eq!(stun.min, Some(207.0)); // Exact T2 floor of +209(207-253)

    let mana_rec = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_1412217137")
        .expect("flask mana recovery explicit missing");
    assert!(!mana_rec.enabled);
}

#[test]
fn parse_void_flux_currency_and_ninja_lookup() {
    let raw = "Item Class: Stackable Currency\nRarity: Currency\nVoid Flux\n--------\nStack Size: 1/10\n--------\nTransforms a random Fire, Cold or Lightning Resistance modifier on an item to\nan equivalent Chaos resistance modifier\n--------\nRight click this item then left click on a magic or rare item to apply it.\n";
    let item = parse_item_text(raw).expect("Void Flux should parse");
    assert_eq!(item.rarity, Rarity::Currency);
    assert_eq!(item.base_type, "Void Flux");
    assert_eq!(item.stack_size, Some((1, 10)));
    assert!(item.is_ninja_candidate());

    let mut ninja = NinjaPrices::empty("Conquerors of Wraeclast");
    ninja.by_name.insert("void flux".to_string(), 41.35);
    assert_eq!(ninja.lookup(&item.base_type), Some(41.35));
}

#[test]
fn pseudo_totals_poe2_str_life_and_hybrid_chaos_res() {
    let db = load_stats_db();
    let raw = "Item Class: Rings\nRarity: Rare\nTest Loop\nIron Ring\n--------\nItem Level: 75\n--------\n+50 to maximum Life\n+30 to Strength\n+15% to Fire and Chaos Resistances\n";
    let item = parse_item_text(raw).expect("parse failed");
    let totals = db.pseudo_totals(&item);

    let life_id = db.pseudo.life.as_ref().expect("life pseudo id");
    let ele_id = db.pseudo.total_ele_res.as_ref().expect("ele res pseudo id");
    let chaos_id = db.pseudo.chaos_res.as_ref().expect("chaos res pseudo id");
    // 50 flat + 30*2 from Strength = 110
    assert_eq!(totals.get(life_id).copied(), Some(110.0));
    assert_eq!(totals.get(ele_id).copied(), Some(15.0));
    assert_eq!(totals.get(chaos_id).copied(), Some(15.0));
}

#[test]
fn waystone_tier_and_standard_armour_weapon_filters() {
    let db = load_stats_db();
    let cfg = SearchConfig::default();

    let ws_raw = "Item Class: Waystones\nRarity: Rare\nHarsh Waystone\nWaystone (Tier 15)\n--------\nWaystone Tier: 15\n--------\nItem Level: 80\n";
    let ws = parse_item_text(ws_raw).expect("waystone parse");
    assert_eq!(ws.map_tier, Some(15));
    let (ws_q, _) = build_query(&ws, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(
        ws_q["query"]["filters"]["map_filters"]["filters"]["map_tier"]["min"],
        15
    );
    assert_eq!(
        ws_q["query"]["filters"]["map_filters"]["filters"]["map_tier"]["max"],
        15
    );

    let es_raw = "Item Class: Body Armours\nRarity: Rare\nAstral Robe\nVile Robe\n--------\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\n+80 to maximum Energy Shield\n+90 to maximum Life\n";
    let chest = parse_item_text(es_raw).expect("chest parse");
    let (es_q, es_rows) = build_query(&chest, &db, SearchMode::Standard, &cfg, None);
    // 0% quality 500 ES normalizes to Q20 = 600 ES -> 85% human breakpoint = 510.
    assert_eq!(
        es_q["query"]["filters"]["equipment_filters"]["filters"]["es"]["min"],
        510.0
    );
    let es_eq = es_rows
        .iter()
        .find(|r| r.stat_id == "__es")
        .expect("__es equip row present");
    assert_eq!(es_eq.kind, "equip");
    assert_eq!(es_eq.value, 600.0);
    assert_eq!(es_eq.max, None);
    // Local ES mod is unticked in Standard since equipment_filters.es covers it.
    let local_es = es_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_4052037485")
        .expect("local es row present");
    assert!(!local_es.enabled);
}

#[test]
fn rate_limiter_desync_pad_and_fail_fast() {
    let rules = poe2_price_core::ratelimit::parse_rules("5:10:60,15:60:300");
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].window, std::time::Duration::from_secs(12));
    assert_eq!(rules[1].window, std::time::Duration::from_secs(62));

    let rl = RateLimiter::search_default();
    rl.mark_rate_limited(15);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let res = rt.block_on(rl.acquire_or_fail_fast(std::time::Duration::from_secs(2)));
    assert!(
        res.is_err(),
        "expected immediate fail-fast error when blocked"
    );
    assert!(res.unwrap_err() >= 10);
}

#[test]
fn classifier_four_routes_and_pre_triage() {
    let currency = parse_item_text(
        "Item Class: Stackable Currency\nRarity: Currency\nExalted Orb\n--------\nStack Size: 10/20\n",
    )
    .unwrap();
    assert_eq!(classify_item(&currency), ItemRoute::Stackable);

    let unique = parse_item_text(
        "Item Class: Boots\nRarity: Unique\nWanderlust\nWrapped Sandals\n--------\nItem Level: 40\n--------\n20(15-20)% increased Movement Speed\n",
    )
    .unwrap();
    let ut = triage_item(&unique);
    assert_eq!(ut.route, ItemRoute::Unique);
    assert_eq!(ut.badge, TriageBadge::HighPotential);

    let crafting_rare = parse_item_text(
        "Item Class: Boots\nRarity: Rare\nStorm Pace\nLaced Boots\n--------\nItem Level: 82\n--------\n{ Prefix Modifier \"Cheetah\" (Tier: 1) }\n35% increased Movement Speed\n{ Prefix Modifier \"Vigorous\" (Tier: 2) }\n+85 to maximum Life\n{ Suffix Modifier \"of the Phoenix\" (Tier: 2) }\n+38% to Fire Resistance\n",
    )
    .unwrap();
    assert_eq!(crafting_rare.open_prefixes, 1);
    assert_eq!(crafting_rare.open_suffixes, 2);
    let ct = triage_item(&crafting_rare);
    assert_eq!(ct.route, ItemRoute::CraftingBase);
    assert_eq!(ct.badge, TriageBadge::CraftingBase);

    let ring = parse_item_text(&load_fixture("rare_ring_plain.txt")).unwrap();
    assert_eq!(classify_item(&ring), ItemRoute::WearableRare);
}

#[test]
fn wearable_rare_uses_category_and_human_breakpoints() {
    let db = load_stats_db();
    let cfg = SearchConfig::default();

    let sword_raw = "Item Class: Two Hand Swords\nRarity: Rare\nDoom Edge\nGreatsword\n--------\nItem Level: 75\n--------\n+120% increased Physical Damage\n+22% increased Attack Speed\n+33% increased Critical Hit Chance\n+43 to Strength\n+37 to Dexterity\n+18% to Fire Resistance\n";
    let sword = parse_item_text(sword_raw).unwrap();
    assert_eq!(classify_item(&sword), ItemRoute::WearableRare);
    let (q, rows) = build_query(&sword, &db, SearchMode::Standard, &cfg, None);
    assert!(
        q["query"].get("type").is_none(),
        "WearableRare should search by category, not base name"
    );
    assert_eq!(
        q["query"]["filters"]["type_filters"]["filters"]["category"]["option"],
        "weapon.twosword"
    );
    // Human-rounded breakpoints: every enabled min >= 20 should be divisible by 5 (or 10 if >= 100).
    for r in rows.iter().filter(|r| r.enabled) {
        if let Some(min_v) = r.min {
            if min_v >= 100.0 {
                assert_eq!(
                    (min_v as i64) % 10,
                    0,
                    "expected multiple of 10 for {} ({})",
                    r.label,
                    min_v
                );
            } else if min_v >= 20.0 {
                assert_eq!(
                    (min_v as i64) % 5,
                    0,
                    "expected multiple of 5 for {} ({})",
                    r.label,
                    min_v
                );
            }
        }
    }
    // Standard mode ALWAYS requires all checked filters ("and"), never dropping chase mods via "count".
    if rows.iter().any(|r| r.enabled && r.kind != "equip") {
        assert_eq!(q["query"]["stats"][0]["type"], "and");
    }

    // Complexity budgeter drops excess filters.
    let mut many = (0..12)
        .map(|i| poe2_price_core::FilterRow {
            stat_id: format!("explicit.stat_{}", i),
            label: format!("mod {}", i),
            value: 10.0,
            min: Some(5.0),
            max: None,
            option: None,
            enabled: true,
            kind: "explicit".to_string(),
            affix_tag: None,
            extra_stats: vec![],
            mod_name: None,
            inverted: false,
            roll_bounds: None,
            alt_ids: vec![],
        })
        .collect::<Vec<_>>();
    poe2_price_core::query::enforce_complexity_budget(&mut many, "Boots");
    let cost: usize = 15 + many.iter().filter(|r| r.enabled).count() * 10;
    assert!(cost <= 90, "complexity cost {} exceeded budget", cost);
}

#[test]
fn valuator_buyout_kind_weighting() {
    let now = Utc::now();
    let samples = vec![
        ListingSample {
            price_ex: Some(10.0),
            indexed: Some(now),
            account: "tab1".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(10.0),
            indexed: Some(now),
            account: "tab2".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(20.0),
            indexed: Some(now),
            account: "bo1".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(20.0),
            indexed: Some(now),
            account: "bo2".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(20.0),
            indexed: Some(now),
            account: "bo3".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
    ];
    let est = estimate(&samples, now);
    // InstantBuyout weight (3.0) dominates DumpTab weight (0.8), so median is 20 ex.
    assert_eq!(est.list_price_ex, 20.0);
}

#[test]
fn normalizer_strips_iron_rune_and_normalizes_q20() {
    use poe2_price_core::{normalize_listing_price, normalize_user_item, ItemSummary, Listing};
    let mut ninja = NinjaPrices::empty("Conquerors of Wraeclast");
    ninja.by_name.insert("iron rune".to_string(), 1.0);
    ninja
        .by_name
        .insert("soul core of azcapa".to_string(), 15.0);

    let bow_raw = "Item Class: Bows\nRarity: Rare\nStorm Reach\nDualstring Bow\n--------\nQuality: +10% (augmented)\nPhysical Damage: 100-200 (augmented)\nAttacks per Second: 1.2\n--------\nItem Level: 75\n--------\n40% increased Physical Damage (rune)\n--------\n100% increased Physical Damage\n";
    let bow = parse_item_text(bow_raw).unwrap();
    let norm = normalize_user_item(&bow, &ninja);
    // Two Iron Runes (20% each) inferred from 40% rune mod.
    assert_eq!(norm.socketed_names.len(), 2);
    assert_eq!(norm.socketable_value_ex, 2.0);
    assert!(
        norm.q20_pdps.unwrap() < 180.0 * (1.20 / 1.10),
        "Iron Rune should be stripped from pDPS"
    );

    let mut listing = Listing {
        listing_id: "l1".into(),
        price_amount: 40.0,
        currency: "exalted".into(),
        price_ex: Some(40.0),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(40.0),
        indexed: Some(Utc::now()),
        account: "seller1".into(),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: String::new(),
            type_line: "Dualstring Bow".into(),
            ilvl: Some(75),
            mods: Vec::new(),
            corrupted: false,
            rarity: Rarity::Rare,
            dps: Some(250.0),
            pdps: Some(250.0),
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: Some(20),
            sockets: 2,
            socketed_items: vec!["Soul Core of Azcapa".into()],
            implicit_mods: Vec::new(),
            rune_mods: Vec::new(),
            fractured_mods: Vec::new(),
            enchant_mods: Vec::new(),
            explicit_mods: Vec::new(),
            fractured_tiers: Vec::new(),
            explicit_tiers: Vec::new(),
        },
        stat_ids: Vec::new(),
        stat_values: Vec::new(),
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_score: 1.0,
        diff_summary: None,
    };
    normalize_listing_price(&mut listing, &ninja);
    assert_eq!(listing.socketable_value_ex, 15.0);
    // PoE 2 economics: socketable value is informational only, never subtracted from comp prices.
    assert_eq!(listing.adjusted_price_ex, Some(40.0));
}

#[test]
fn velocity_tracker_infers_sold_and_computes_48h_momentum() {
    use poe2_price_core::{
        apply_velocity_adjustment, ItemSummary, Listing, VelocitySignal, VelocityTracker,
    };
    let tmp_dir = std::env::temp_dir().join(format!("poe2_vel_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let mut tracker = VelocityTracker::load(&tmp_dir);
    let now = Utc::now();
    let mk = |id: &str, acct: &str, p: f64, bk: BuyoutKind| Listing {
        listing_id: id.into(),
        price_amount: p,
        currency: "exalted".into(),
        price_ex: Some(p),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(p),
        indexed: Some(now),
        account: acct.into(),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: String::new(),
            type_line: "Ruby Ring".into(),
            ilvl: Some(75),
            mods: Vec::new(),
            corrupted: false,
            rarity: Rarity::Rare,
            dps: None,
            pdps: None,
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: None,
            sockets: 0,
            socketed_items: Vec::new(),
            implicit_mods: Vec::new(),
            rune_mods: Vec::new(),
            fractured_mods: Vec::new(),
            enchant_mods: Vec::new(),
            explicit_mods: Vec::new(),
            fractured_tiers: Vec::new(),
            explicit_tiers: Vec::new(),
        },
        stat_ids: Vec::new(),
        stat_values: Vec::new(),
        buyout_kind: bk,
        similarity_score: 1.0,
        diff_summary: None,
    };

    let t0 = now - Duration::minutes(10);
    let snap1 = vec![
        mk("sold1", "alice", 20.0, BuyoutKind::InstantBuyout),
        mk("dump1", "bob", 10.0, BuyoutKind::DumpTab),
        mk("dump2", "bob", 11.0, BuyoutKind::DumpTab),
        mk("dump3", "bob", 12.0, BuyoutKind::DumpTab),
        mk("keep1", "carol", 25.0, BuyoutKind::InstantBuyout),
    ];
    assert!(tracker
        .ingest_snapshot("Test", "q1", "Rings", &snap1, t0)
        .is_empty());

    let snap2 = vec![mk("keep1", "carol", 25.0, BuyoutKind::InstantBuyout)];
    let sales = tracker.ingest_snapshot("Test", "q1", "Rings", &snap2, now);
    // Alice's InstantBuyout is LikelySold; Bob's 3 simultaneous disappearances are ExpiredOrDelisted.
    assert_eq!(sales.len(), 1);
    assert_eq!(sales[0].listing_id, "sold1");

    let mut est = estimate(
        &[ListingSample {
            price_ex: Some(20.0),
            indexed: Some(now),
            account: "a".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        }],
        now,
    );
    let prev_qs = est.quick_sell_ex;
    apply_velocity_adjustment(
        &mut est,
        &VelocitySignal {
            velocity_48h_pct: Some(-25.0),
            sample_count: 6,
            label: "▼ -25% (48h)".into(),
        },
    );
    assert!(est.quick_sell_ex < prev_qs);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn ml_gbdt_trains_and_predicts_under_2ms() {
    use poe2_price_core::{LocalMlModel, Observation, SlotGroup, FEATURE_DIM};
    let now = Utc::now();
    let mut obs = Vec::new();
    for i in 0..24 {
        let high = i % 2 == 1;
        obs.push(Observation {
            listing_key: None,
            seller_key: None,
            league: "Test".into(),
            item_class: "Bows".into(),
            base_type: "Dualstring Bow".into(),
            rarity: Rarity::Rare,
            ilvl: Some(if high { 82 } else { 55 }),
            stats: vec![("__pdps".into(), if high { 500.0 } else { 140.0 })],
            price_ex: if high { 180.0 } else { 5.0 },
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
    }
    let model = LocalMlModel::train(&obs, &[]);
    let mut low_feat = [0.0; FEATURE_DIM];
    low_feat[0] = 55.0;
    low_feat[5] = 140.0;
    let mut high_feat = [0.0; FEATURE_DIM];
    high_feat[0] = 82.0;
    high_feat[5] = 500.0;

    let t0 = std::time::Instant::now();
    let (lq25, lq50, lq75, ln) = model
        .predict("Test", SlotGroup::Weapon, &low_feat)
        .expect("low pred");
    let (hq25, hq50, hq75, hn) = model
        .predict("Test", SlotGroup::Weapon, &high_feat)
        .expect("high pred");
    assert!(t0.elapsed() < std::time::Duration::from_millis(5));
    assert_eq!(ln, 24);
    assert_eq!(hn, 24);
    assert!(lq25 <= lq50 && lq50 <= lq75);
    assert!(hq25 <= hq50 && hq50 <= hq75);
    assert!(
        hq50 > lq50 * 5.0,
        "expected high-DPS bow ({}) >> low-DPS ({})",
        hq50,
        lq50
    );
}

#[test]
fn tier_bounds_pin_discrete_skills_and_skip_local_armour_and_requires() {
    let db = StatDb::from_json_str(
        r##"{"result":[
            {"id":"pseudo","entries":[
                {"id":"pseudo.pseudo_total_elemental_resistance","text":"+#% total Elemental Resistance","type":"pseudo"}
            ]},
            {"id":"explicit","entries":[
                {"id":"explicit.stat_2451402625","text":"#% increased Armour and Evasion","type":"explicit"},
                {"id":"explicit.stat_3299347043","text":"# to maximum Life","type":"explicit"},
                {"id":"explicit.stat_3372524247","text":"#% to Fire Resistance","type":"explicit"},
                {"id":"explicit.stat_9187492","text":"# to Level of all Melee Skills","type":"explicit"}
            ]}
        ]}"##,
    )
    .expect("stat db");
    let raw = "Item Class: Gloves\nRarity: Rare\nBrimstone Nails\nCultist Gauntlets\n--------\nQuality: +20%\nArmour: 223\nEvasion Rating: 205\n--------\nRequires: Level 75, 52 Str, 52 Dex\n--------\nItem Level: 79\n--------\n{ Prefix Modifier \"Frigid\" (Tier: 6) — Damage, Cold }\nAdds 5(4-6) to 9(8-11) Cold damage to Attacks\n{ Prefix Modifier \"Stout\" (Tier: 2) — Life }\n+150(140-159) to maximum Life\n{ Prefix Modifier \"Reinforced\" (Tier: 3) — Defences }\n90(85-100)% increased Armour and Evasion\n{ Suffix Modifier \"of the Volcano\" (Tier: 2) — Resistance }\n+40(36-40)% to Fire Resistance\n{ Suffix Modifier \"of Bastion\" (Tier: 3) — Defences }\n+29(24-30)% of Armour also applies to Elemental Damage\n{ Suffix Modifier \"of the Pugilist\" (Tier: 2) — Attack }\n+1(1-1) to Level of all Melee Skills\n";
    let item = parse_item_text(raw).expect("gloves parse");
    assert_eq!(classify_item(&item), ItemRoute::WearableRare);
    assert_eq!(item.requirements.level, Some(75));
    assert_eq!(item.requirements.str_req, Some(52));
    assert_eq!(item.requirements.dex_req, Some(52));
    assert!(
        !item.mods.iter().any(|m| m.text.contains("Requires:")),
        "Requires line leaked into mods: {:?}",
        item.mods
    );

    let cfg = SearchConfig::default();
    let (_q, rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);

    let melee = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_9187492")
        .expect("melee skills row");
    assert_eq!(melee.min, Some(1.0));
    assert_eq!(melee.max, Some(1.0));

    let life = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_3299347043")
        .expect("life row");
    assert!(
        life.min.unwrap() >= 140.0,
        "life min {:?} below tier floor",
        life.min
    );
    assert_eq!(life.max, Some(159.0));

    let local_def = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_2451402625")
        .expect("local armour/evasion row");
    assert!(
        !local_def.enabled,
        "local armour/evasion should not double-filter with equipment_filters"
    );

    let ele_res = rows
        .iter()
        .find(|r| r.stat_id == "pseudo.pseudo_total_elemental_resistance")
        .expect("ele res pseudo row");
    assert!(ele_res.min.is_some());
    assert!(ele_res.max.is_some());
}

#[test]
fn essence_crafted_attack_skills_and_split_ele_weapon_dps() {
    let db = StatDb::from_json_str(
        r##"{"result":[
            {"id":"explicit","entries":[
                {"id":"explicit.stat_1509134228","text":"#% increased Physical Damage","type":"explicit"},
                {"id":"explicit.stat_3336890334","text":"Adds # to # Lightning Damage","type":"explicit"},
                {"id":"explicit.stat_1940865751","text":"Adds # to # Physical Damage","type":"explicit"},
                {"id":"explicit.stat_210067635","text":"#% increased Attack Speed (Local)","type":"explicit"},
                {"id":"explicit.stat_3035140377","text":"# to Level of all Attack Skills","type":"explicit"}
            ]},
            {"id":"fractured","entries":[
                {"id":"fractured.stat_1509134228","text":"#% increased Physical Damage","type":"fractured"}
            ]},
            {"id":"crafted","entries":[
                {"id":"crafted.stat_3035140377","text":"# to Level of all Attack Skills","type":"crafted"}
            ]},
            {"id":"implicit","entries":[
                {"id":"implicit.stat_548198834","text":"#% increased Melee Strike Range with this weapon","type":"implicit"}
            ]}
        ]}"##,
    )
    .expect("stat db");
    let raw = "Item Class: Two Hand Swords\nRarity: Rare\nPhoenix Thirst\nGreatsword\n--------\nQuality: +20% (augmented)\nPhysical Damage: 316-682 (augmented)\nLightning Damage: 14-256 (lightning)\nCritical Hit Chance: 7.50%\nAttacks per Second: 1.25 (augmented)\n--------\nRequires: Level 73, 171 (augmented) Str, 62 (augmented) Dex\n--------\nSockets: S S \n--------\nItem Level: 79\n--------\n36% increased Physical Damage (rune)\n--------\n{ Implicit Modifier — Attack }\n25% increased Melee Strike Range with this weapon\n--------\n{ Fractured Prefix Modifier \"Bloodthirsty\" (Tier: 4) — Damage, Physical, Attack }\n110(110-134)% increased Physical Damage\n{ Prefix Modifier \"Electrocuting\" (Tier: 2) — Damage, Elemental, Lightning, Attack }\nAdds 14(1-15) to 256(219-275) Lightning Damage\n{ Prefix Modifier \"Annealed\" (Tier: 4) — Damage, Physical, Attack }\nAdds 26(17-27) to 41(30-45) Physical Damage\n{ Suffix Modifier \"of Infamy\" (Tier: 2) — Attack, Speed }\n25(23-25)% increased Attack Speed\n{ Crafted Suffix Modifier \"of the Essence\" (Tier: 1) — Attack }\n+3 to Level of all Attack Skills\n--------\nFractured Item\n";
    let item = parse_item_text(raw).expect("sword parse");
    assert_eq!(item.requirements.level, Some(73));
    assert_eq!(item.requirements.str_req, Some(171));
    assert_eq!(item.requirements.dex_req, Some(62));
    assert_eq!(item.open_prefixes, 0);
    assert_eq!(item.open_suffixes, 1);
    assert_eq!(classify_item(&item), ItemRoute::WearableRare);

    let wp = item.weapon_props.as_ref().expect("weapon props");
    let pdps = wp.pdps().expect("pdps");
    let edps = wp.edps().expect("edps");
    assert!((pdps - 623.75).abs() < 0.05, "pdps was {}", pdps);
    assert!((edps - 168.75).abs() < 0.05, "edps was {}", edps);

    let cfg = SearchConfig::default();
    let (_q, rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);

    let atk = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_3035140377")
        .expect("attack skills row mapped to explicit");
    assert!(atk.enabled, "expected +3 Attack Skills to be enabled");
    assert_eq!(atk.min, Some(3.0));
    assert_eq!(atk.max, Some(3.0));

    let phys = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_1509134228")
        .expect("fractured phys % mapped to explicit");
    assert!(
        !phys.enabled,
        "local phys % should be skipped when pdps filter is set"
    );

    let light = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_3336890334")
        .expect("lightning flat damage row");
    assert!(
        light.enabled,
        "T2 lightning prefix must stay enabled when only pdps is filtered"
    );

    let aspd = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_210067635")
        .expect("attack speed row");
    assert!(
        aspd.enabled,
        "T2 25% attack speed must stay enabled alongside pdps"
    );

    // Low-tier Attack Speed (T6 8%) should still be skipped when pdps is filtered.
    let low_as = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nSlow Blade\nGreatsword\n--------\nPhysical Damage: 250-500\nAttacks per Second: 1.10\n--------\nItem Level: 79\n--------\n{ Prefix Modifier \"Bloodthirsty\" (Tier: 4) }\n110% increased Physical Damage\n{ Suffix Modifier \"of Skill\" (Tier: 6) }\n8% increased Attack Speed\n",
    )
    .unwrap();
    let (_lq, l_rows) = build_query(&low_as, &db, SearchMode::Standard, &cfg, None);
    assert!(
        !l_rows
            .iter()
            .find(|r| r.stat_id == "explicit.stat_210067635")
            .unwrap()
            .enabled,
        "low-tier T6 attack speed should stay skipped under pdps"
    );

    // Pure elemental weapon (edps emitted) skips local flat Lightning.
    let ele_wpn = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nStorm Blade\nGreatsword\n--------\nPhysical Damage: 40-80\nLightning Damage: 100-400\nAttacks per Second: 1.25\n--------\nItem Level: 79\n--------\n{ Prefix Modifier \"Electrocuting\" (Tier: 2) }\nAdds 100 to 400 Lightning Damage\n",
    )
    .unwrap();
    let (_eq, e_rows) = build_query(&ele_wpn, &db, SearchMode::Standard, &cfg, None);
    assert!(e_rows.iter().any(|r| r.stat_id == "__edps" && r.enabled));
    assert!(
        !e_rows
            .iter()
            .find(|r| r.stat_id == "explicit.stat_3336890334")
            .unwrap()
            .enabled,
        "local flat lightning should be skipped when edps filter is emitted"
    );
}

#[test]
fn boots_ms_cliff_and_exceptional_sockets_and_archetype_pruning() {
    use poe2_price_core::{detect_item_archetype, has_exceptional_sockets, ItemArchetype};

    let db = StatDb::from_json_str(
        r##"{"result":[
            {"id":"explicit","entries":[
                {"id":"explicit.stat_ms","text":"#% increased Movement Speed","type":"explicit"},
                {"id":"explicit.stat_life","text":"# to maximum Life","type":"explicit"},
                {"id":"explicit.stat_spell","text":"#% increased Spell Damage","type":"explicit"},
                {"id":"explicit.stat_atk_cold","text":"Adds # to # Cold Damage to Attacks","type":"explicit"},
                {"id":"explicit.stat_cast","text":"#% increased Cast Speed","type":"explicit"}
            ]}
        ]}"##,
    )
    .expect("stat db");

    let boots35 = parse_item_text(
        "Item Class: Boots\nRarity: Rare\nWind Stride\nLaced Boots\n--------\nSockets: S S \n--------\nItem Level: 80\n--------\n35% increased Movement Speed\n+90 to maximum Life\n",
    )
    .unwrap();
    assert!(has_exceptional_sockets(&boots35));
    let t = triage_item(&boots35);
    assert!(
        t.reason.contains("exceptional sockets"),
        "reason: {}",
        t.reason
    );
    let (q35, rows35) = build_query(
        &boots35,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    assert_eq!(
        q35["query"]["filters"]["equipment_filters"]["filters"]["rune_sockets"]["min"],
        2
    );
    let ms35 = rows35
        .iter()
        .find(|r| r.stat_id == "explicit.stat_ms")
        .unwrap();
    assert_eq!(ms35.min, Some(35.0));
    assert_eq!(ms35.max, None);

    let boots30 = parse_item_text(
        "Item Class: Boots\nRarity: Rare\nPace Step\nLaced Boots\n--------\nSockets: S \n--------\nItem Level: 75\n--------\n30% increased Movement Speed\n+70 to maximum Life\n",
    )
    .unwrap();
    assert!(!has_exceptional_sockets(&boots30));
    let (_, rows30) = build_query(
        &boots30,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let ms30 = rows30
        .iter()
        .find(|r| r.stat_id == "explicit.stat_ms")
        .unwrap();
    assert_eq!(ms30.min, Some(30.0));
    assert_eq!(ms30.max, Some(34.0));

    let wand = parse_item_text(
        "Item Class: Wands\nRarity: Rare\nStorm Wand\nAttuned Wand\n--------\nItem Level: 78\n--------\n+75% increased Spell Damage\n+20% increased Cast Speed\nAdds 5 to 9 Cold Damage to Attacks\n",
    )
    .unwrap();
    assert_eq!(detect_item_archetype(&wand), ItemArchetype::Caster);
    let (_, w_rows) = build_query(
        &wand,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let atk_cold = w_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_atk_cold")
        .unwrap();
    assert!(
        !atk_cold.enabled,
        "flat attack damage should be pruned on a Caster wand"
    );
}

#[test]
fn post_fetch_similarity_and_stale_market_discount() {
    use poe2_price_core::{score_listing_similarity, ItemSummary, Listing};
    let user = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nIron Band\nIron Ring\n--------\nItem Level: 75\n--------\n+60 to maximum Life\n+30% to Fire Resistance\n",
    )
    .unwrap();
    let inflated = Listing {
        listing_id: "L1".into(),
        price_amount: 100.0,
        currency: "exalted".into(),
        price_ex: Some(100.0),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(100.0),
        indexed: Some(Utc::now()),
        account: "seller1".into(),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: "God Ring".into(),
            type_line: "Iron Ring".into(),
            ilvl: Some(82),
            mods: vec![
                "+65 to maximum Life".into(),
                "+15% increased Attack Speed".into(),
                "+25% increased Rarity of Items found".into(),
                "+45% to Fire Resistance".into(),
                "+40% to Cold Resistance".into(),
            ],
            corrupted: false,
            rarity: Rarity::Rare,
            dps: None,
            pdps: None,
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: None,
            sockets: 0,
            socketed_items: vec![],
            implicit_mods: vec![],
            rune_mods: vec![],
            fractured_mods: vec![],
            enchant_mods: vec![],
            explicit_mods: vec![
                "+65 to maximum Life".into(),
                "+15% increased Attack Speed".into(),
                "+25% increased Rarity of Items found".into(),
                "+45% to Fire Resistance".into(),
                "+40% to Cold Resistance".into(),
            ],
            fractured_tiers: vec![],
            explicit_tiers: vec![],
        },
        stat_ids: vec![],
        stat_values: vec![],
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_score: 1.0,
        diff_summary: None,
    };
    let (sim, diff) = score_listing_similarity(&user, &inflated);
    assert!(
        sim < 0.55,
        "expected low similarity for inflated ring, got {}",
        sim
    );
    assert!(diff.is_some());

    // Similarity weighting pulls estimate toward exact comps over inflated comps.
    let now = Utc::now();
    let est_sim = estimate(
        &[
            ListingSample {
                price_ex: Some(10.0),
                indexed: Some(now),
                account: "e1".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
            ListingSample {
                price_ex: Some(12.0),
                indexed: Some(now),
                account: "e2".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
            ListingSample {
                price_ex: Some(12.0),
                indexed: Some(now),
                account: "e3".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
            ListingSample {
                price_ex: Some(100.0),
                indexed: Some(now),
                account: "hi1".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: sim,
            },
            ListingSample {
                price_ex: Some(100.0),
                indexed: Some(now),
                account: "hi2".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: sim,
            },
        ],
        now,
    );
    assert!(
        est_sim.list_price_ex <= 15.0,
        "expected exact comps to dominate, got {}",
        est_sim.list_price_ex
    );

    // Stale market (>= 120h median age) applies unsold-inventory Quick-Sell discount.
    let old_ts = now - Duration::days(6);
    let est_stale = estimate(
        &[
            ListingSample {
                price_ex: Some(20.0),
                indexed: Some(old_ts),
                account: "s1".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
            ListingSample {
                price_ex: Some(20.0),
                indexed: Some(old_ts),
                account: "s2".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
            ListingSample {
                price_ex: Some(20.0),
                indexed: Some(old_ts),
                account: "s3".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
            ListingSample {
                price_ex: Some(20.0),
                indexed: Some(old_ts),
                account: "s4".into(),
                buyout_kind: BuyoutKind::InstantBuyout,
                similarity_weight: 1.0,
            },
        ],
        now,
    );
    assert!(
        est_stale.quick_sell_ex < 17.0,
        "expected stale discount on quick_sell, got {}",
        est_stale.quick_sell_ex
    );
    assert!(est_stale.notes.iter().any(|n| n.contains("Stale market")));
}

#[test]
fn trade_extended_hashes_and_mods_populate_listing_features() {
    use poe2_price_core::trade::parse_listing_json_with_stats;
    use poe2_price_core::{extract_listing_features, SlotGroup};
    let mut ninja = NinjaPrices::empty("Test");
    ninja.divine_in_ex = Some(200.0);
    let entry = serde_json::json!({
        "id": "listing_abc",
        "listing": {
            "fee": 500,
            "indexed": "2026-12-24T08:00:00Z",
            "account": { "name": "pro_trader" },
            "price": { "type": "~b/o", "amount": 2.0, "currency": "divine" }
        },
        "item": {
            "name": "Grip of Doom",
            "typeLine": "Cultist Gauntlets",
            "ilvl": 80,
            "rarity": "Rare",
            "corrupted": false,
            "sockets": [{}],
            "properties": [{ "name": "Quality", "values": [["+20%", 1]] }],
            "explicitMods": [
                "+145 to maximum Life",
                "+40% to Fire Resistance",
                "+1 to Level of all Melee Skills"
            ],
            "extended": {
                "ar": 220.0,
                "ev": 200.0,
                "hashes": {
                    "explicit": [
                        ["explicit.stat_3299347043", [0]],
                        ["explicit.stat_3372524247", [1]],
                        ["explicit.stat_9187492", [2]]
                    ]
                },
                "mods": {
                    "explicit": [
                        { "tier": "P2" },
                        { "tier": "S2" },
                        { "tier": "S2" }
                    ]
                }
            }
        }
    });
    let l =
        parse_listing_json_with_stats(&entry, &ninja, &load_stats_db()).expect("parsed listing");
    assert_eq!(l.price_ex, Some(400.0));
    assert!(l
        .stat_values
        .iter()
        .any(|(k, v)| k == "explicit.stat_3299347043" && (*v - 145.0).abs() < 0.1));
    assert!(l
        .stat_values
        .iter()
        .any(|(k, v)| k == "__open_p" && (*v - 2.0).abs() < 0.1));
    assert!(l
        .stat_values
        .iter()
        .any(|(k, v)| k == "__open_s" && (*v - 1.0).abs() < 0.1));
    let (slot, feat) = extract_listing_features("Gloves", &l);
    assert_eq!(slot, SlotGroup::Gloves);
    assert!((feat[1] - 2.0).abs() < 0.1);
    assert!((feat[2] - 1.0).abs() < 0.1);
    assert!((feat[12] - 40.0).abs() < 0.1);
    assert!((feat[14] - 145.0).abs() < 0.1);
    assert!((feat[16] - 1.0).abs() < 0.1);
}

#[test]
fn ml_fine_slot_depth2_cqr_and_hedonic_residual_comps() {
    use poe2_price_core::{LocalMlModel, Observation, SlotGroup, FEATURE_DIM};
    let now = Utc::now();
    let mut obs = Vec::new();
    for i in 0..30 {
        let high = i % 2 == 1;
        obs.push(Observation {
            listing_key: None,
            seller_key: None,
            league: "Test".into(),
            item_class: "Gloves".into(),
            base_type: "Cultist Gauntlets".into(),
            rarity: Rarity::Rare,
            ilvl: Some(if high { 80 } else { 65 }),
            stats: vec![
                ("__life".into(), if high { 150.0 } else { 60.0 }),
                ("__skills".into(), if high { 2.0 } else { 0.0 }),
            ],
            price_ex: if high { 120.0 } else { 5.0 },
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
        obs.push(Observation {
            listing_key: None,
            seller_key: None,
            league: "Test".into(),
            item_class: "Body Armours".into(),
            base_type: "Vile Robe".into(),
            rarity: Rarity::Rare,
            ilvl: Some(82),
            stats: vec![("__es".into(), 700.0)],
            price_ex: 1500.0,
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
    }
    let model = LocalMlModel::train(&obs, &[]);
    let mut low_g = [0.0; FEATURE_DIM];
    low_g[0] = 65.0;
    low_g[14] = 60.0;
    let mut high_g = [0.0; FEATURE_DIM];
    high_g[0] = 80.0;
    high_g[14] = 150.0;
    high_g[16] = 2.0;

    let (q25, q50, q75, n) = model
        .predict("Test", SlotGroup::Gloves, &low_g)
        .expect("gloves pred");
    assert_eq!(n, 30, "Gloves must not blend with BodyArmour");
    assert!(q25 <= q50 && q50 <= q75);
    assert!(q50 < 25.0, "low gloves skewed by 1500ex chests: {}", q50);

    let (g_low, _) = model
        .predict_log("Test", SlotGroup::Gloves, &low_g)
        .unwrap();
    let (g_high, _) = model
        .predict_log("Test", SlotGroup::Gloves, &high_g)
        .unwrap();
    assert!(
        g_high > g_low + 1.5,
        "expected positive hedonic delta for +2 Skills & 150 Life"
    );
}

#[test]
fn estimator_multi_bait_upper_trim_and_neff_confidence() {
    let now = Utc::now();
    let samples = vec![
        // 3 coordinated low price-fixers
        ListingSample {
            price_ex: Some(1.0),
            indexed: Some(now),
            account: "f1".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(1.5),
            indexed: Some(now),
            account: "f2".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(2.0),
            indexed: Some(now),
            account: "f3".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        // Real cluster ~12 ex
        ListingSample {
            price_ex: Some(11.0),
            indexed: Some(now),
            account: "a1".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(12.0),
            indexed: Some(now),
            account: "a2".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(12.0),
            indexed: Some(now),
            account: "a3".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(13.0),
            indexed: Some(now),
            account: "a4".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(13.0),
            indexed: Some(now),
            account: "a5".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(14.0),
            indexed: Some(now),
            account: "a6".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        // Extreme dreamer listing (> 5x median)
        ListingSample {
            price_ex: Some(250.0),
            indexed: Some(now),
            account: "dreamer".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
    ];
    let est = estimate(&samples, now);
    assert_eq!(
        est.n_used, 6,
        "expected 3 baits + 1 dreamer trimmed, got {} ({:?})",
        est.n_used, est.notes
    );
    assert!(est.notes.iter().any(|n| n.contains("extreme high")));
    assert!(est.high_ex <= 15.0);

    // Unequal weights lower N_eff and therefore confidence %.
    let skewed = vec![
        ListingSample {
            price_ex: Some(12.0),
            indexed: Some(now),
            account: "u1".into(),
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_weight: 1.0,
        },
        ListingSample {
            price_ex: Some(12.0),
            indexed: Some(now - Duration::days(5)),
            account: "u2".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 0.2,
        },
        ListingSample {
            price_ex: Some(13.0),
            indexed: Some(now - Duration::days(5)),
            account: "u3".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 0.2,
        },
        ListingSample {
            price_ex: Some(13.0),
            indexed: Some(now - Duration::days(5)),
            account: "u4".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 0.2,
        },
        ListingSample {
            price_ex: Some(14.0),
            indexed: Some(now - Duration::days(5)),
            account: "u5".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 0.2,
        },
        ListingSample {
            price_ex: Some(14.0),
            indexed: Some(now - Duration::days(5)),
            account: "u6".into(),
            buyout_kind: BuyoutKind::DumpTab,
            similarity_weight: 0.2,
        },
    ];
    let est_skew = estimate(&skewed, now);
    assert!(est_skew.confidence_pct < est.confidence_pct);
}

#[test]
fn velocity_ignores_page_evicted_tail_listings() {
    use poe2_price_core::{ItemSummary, Listing, VelocityTracker};
    let tmp_dir = std::env::temp_dir().join(format!("poe2_vel_evict_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let mut tracker = VelocityTracker::load(&tmp_dir);
    let now = Utc::now();
    let mk = |id: &str, p: f64| Listing {
        listing_id: id.into(),
        price_amount: p,
        currency: "exalted".into(),
        price_ex: Some(p),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(p),
        indexed: Some(now),
        account: format!("acct_{}", id),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: String::new(),
            type_line: "Ruby Ring".into(),
            ilvl: Some(75),
            mods: vec![],
            corrupted: false,
            rarity: Rarity::Rare,
            dps: None,
            pdps: None,
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: None,
            sockets: 0,
            socketed_items: vec![],
            implicit_mods: vec![],
            rune_mods: vec![],
            fractured_mods: vec![],
            enchant_mods: vec![],
            explicit_mods: vec![],
            fractured_tiers: vec![],
            explicit_tiers: vec![],
        },
        stat_ids: vec![],
        stat_values: vec![],
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_score: 1.0,
        diff_summary: None,
    };

    let t0 = now - Duration::minutes(10);
    let mut snap1: Vec<Listing> = (1..=9)
        .map(|i| mk(&format!("id{}", i), 10.0 + i as f64))
        .collect();
    snap1.push(mk("tail_10", 20.0));
    assert!(tracker
        .ingest_snapshot("Test", "q_evict", "Rings", &snap1, t0)
        .is_empty());

    // Full 10-item page: `tail_10` (20ex) pushed off by cheaper `new_0` (9ex); `id3` (13ex) genuinely sold.
    let mut snap2: Vec<Listing> = vec![mk("new_0", 9.0)];
    for i in [1, 2, 4, 5, 6, 7, 8, 9] {
        snap2.push(mk(&format!("id{}", i), 10.0 + i as f64));
    }
    snap2.push(mk("new_10", 20.0));
    let sales = tracker.ingest_snapshot("Test", "q_evict", "Rings", &snap2, now);
    assert_eq!(sales.len(), 1);
    assert_eq!(sales[0].listing_id, "id3");
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn phase_c_unique_variants_catalysts_anoints_and_sanctified() {
    use poe2_price_core::parse_listing_json;
    let db = StatDb::from_json_str(
        r##"{"result":[
            {"id":"explicit","entries":[
                {"id":"explicit.stat_life","text":"# to maximum Life","type":"explicit"},
                {"id":"explicit.stat_448592698|44","text":"+# to Level of all Tornado Shot Skills","type":"explicit"}
            ]},
            {"id":"enchant","entries":[
                {"id":"enchant.stat_wild","text":"Allocates Wild Storm","type":"enchant"}
            ]}
        ]}"##,
    )
    .expect("stat db");

    // 1. Catalyzed ring de-scales Life roll (120 / 1.20 = 100 -> Standard min <= 90).
    let ring = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nLife Band\nRuby Ring\n--------\nQuality (Life Modifiers): +20% (augmented)\n--------\nItem Level: 78\n--------\n+120 to maximum Life\n",
    )
    .unwrap();
    assert_eq!(ring.quality, Some(20));
    assert_eq!(ring.catalyst_type.as_deref(), Some("Life"));
    let (_, r_rows) = build_query(
        &ring,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let life_r = r_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_life")
        .unwrap();
    assert!(
        life_r.min.unwrap() <= 90.0,
        "expected de-scaled life min <= 90, got {:?}",
        life_r.min
    );

    // 2. Prism of Belief pipe-suffixed variant auto-enabled & pinned in Standard.
    let prism = parse_item_text(
        "Item Class: Jewels\nRarity: Unique\nPrism of Belief\nDiamond\n--------\nItem Level: 80\n--------\n+3 to Level of all Tornado Shot Skills\n",
    )
    .unwrap();
    let (_, p_rows) = build_query(
        &prism,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let ts_row = p_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_448592698|44")
        .expect("prism variant");
    assert!(ts_row.enabled);
    assert_eq!(ts_row.min, Some(3.0));
    assert_eq!(ts_row.max, Some(3.0));

    // 3. Sanctified 3-mod Rare blocks CraftingBase; Anoint exposed as toggleable (off by default).
    let amu = parse_item_text(
        "Item Class: Amulets\nRarity: Rare\nSolar Torque\nGold Amulet\n--------\nItem Level: 82\n--------\nAllocates Wild Storm (enchant)\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 1) }\n+100 to maximum Life\n{ Prefix Modifier \"Brimming\" (Tier: 2) }\n+90 to maximum Mana\n{ Suffix Modifier \"of the Fox\" (Tier: 2) }\n+25 to Dexterity\n--------\nSanctified\n",
    )
    .unwrap();
    assert!(amu.sanctified);
    assert_ne!(classify_item(&amu), ItemRoute::CraftingBase);
    let (_, a_rows) = build_query(
        &amu,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let anoint = a_rows
        .iter()
        .find(|r| r.stat_id == "enchant.stat_wild")
        .expect("anoint row");
    assert!(!anoint.enabled);

    // 4. Trade2 listing separates enchantMods & parses catalyzed Quality.
    let mut ninja = NinjaPrices::empty("Test");
    ninja.divine_in_ex = Some(200.0);
    let entry = serde_json::json!({
        "id": "cat_amu",
        "listing": { "fee": 100, "account": { "name": "s" }, "price": { "amount": 1.0, "currency": "divine" } },
        "item": {
            "name": "Star Torque", "typeLine": "Gold Amulet", "ilvl": 80, "rarity": "Rare",
            "properties": [{ "name": "Quality (Defence Modifiers)", "values": [["+20%", 1]] }],
            "enchantMods": ["Allocates Wild Storm"],
            "explicitMods": ["+90 to maximum Life"]
        }
    });
    let l = parse_listing_json(&entry, &ninja).expect("listing");
    assert_eq!(l.item_summary.quality, Some(20));
    assert_eq!(
        l.item_summary.enchant_mods,
        vec!["Allocates Wild Storm".to_string()]
    );
    assert!(!l
        .item_summary
        .explicit_mods
        .iter()
        .any(|m| m.contains("Wild Storm")));
}

#[test]
fn stackable_currency_bloodvial_uses_ninja_and_never_gear_ml() {
    use poe2_price_core::{
        KnnPredictor, LocalMlModel, Observation, PriceEngine, PriceSource, PriceThresholds,
        SlotGroup, TradeClient,
    };
    use std::sync::Arc;

    assert_eq!(
        SlotGroup::from_item_class("Stackable Currency"),
        SlotGroup::Other
    );
    assert_eq!(SlotGroup::from_item_class("Life Flasks"), SlotGroup::Other);

    let raw = "Item Class: Stackable Currency\nRarity: Currency\nBloodvial of Komaki\n--------\nStack Size: 1/10\n--------\nReplaces a random suffix on a rare item.\n";
    let item = parse_item_text(raw).expect("bloodvial parse");
    assert!(item.is_ninja_candidate());

    let db = StatDb::from_json_str(r#"{"result":[]}"#).expect("empty stat db");
    let trade = Arc::new(TradeClient::new().expect("trade client"));
    let tmp = std::env::temp_dir().join(format!("poe2_bloodvial_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);

    // 1. With poe.ninja Forgemarks entry -> instant Ninja price, no ML.
    let mut ninja = NinjaPrices::empty("Test");
    ninja.divine_in_ex = Some(290.9);
    ninja.by_name.insert("bloodvial of komaki".into(), 184.4);
    let engine = PriceEngine::new(
        trade.clone(),
        db.clone(),
        ninja,
        KnnPredictor::load(tmp.join("obs1.jsonl")),
        "Test".into(),
        SearchConfig::default(),
        PriceThresholds::default(),
        10,
        tmp.clone(),
    );
    let res = engine.predict_instant(&item, SearchMode::Standard);
    assert_eq!(res.source, PriceSource::Ninja);
    assert!((res.estimate.list_price_ex - 184.4).abs() < 0.01);
    assert!(res.ml_estimate.is_none());

    // 2. Without poe.ninja entry + trained Armour GBDT -> MUST NOT return Armour ML.
    let now = Utc::now();
    let armour_obs: Vec<Observation> = (0..30)
        .map(|i| Observation {
            listing_key: None,
            seller_key: None,
            league: "Test".into(),
            item_class: "Body Armours".into(),
            base_type: "Silk Robe".into(),
            rarity: Rarity::Rare,
            ilvl: Some(80),
            stats: vec![("__es".into(), 300.0 + i as f64 * 10.0)],
            price_ex: 6.4,
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        })
        .collect();
    let ml = LocalMlModel::train(&armour_obs, &[]);
    let engine_empty = PriceEngine::new(
        trade,
        db,
        NinjaPrices::empty("Test"),
        KnnPredictor::load(tmp.join("obs2.jsonl")),
        "Test".into(),
        SearchConfig::default(),
        PriceThresholds::default(),
        10,
        tmp.clone(),
    );
    *engine_empty.ml.write().unwrap() = ml;
    let res2 = engine_empty.predict_instant(&item, SearchMode::Standard);
    assert!(
        res2.ml_estimate.is_none(),
        "Currency must never receive Armour ML estimate"
    );
    assert_eq!(res2.estimate.list_price_ex, 0.0);
    assert_eq!(res2.estimate.n_used, 0);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn uncut_gem_matches_level_suffixed_ninja_entry() {
    let mut ninja = NinjaPrices::empty("Test");
    ninja
        .by_name
        .insert("uncut skill gem (level 19)".into(), 42.5);
    ninja
        .sparkline_change
        .insert("uncut skill gem (level 19)".into(), 12.3);

    let item = parse_item_text(
        "Item Class: Skill Gems\nRarity: Gem\nUncut Skill Gem\n--------\nLevel: 19\n",
    )
    .expect("uncut gem parse");
    assert!(item.is_ninja_candidate());
    let (price, chg) = ninja.lookup_item_exchange(&item).expect("uncut match");
    assert!((price - 42.5).abs() < 0.01);
    assert_eq!(chg, Some(12.3));
}

#[test]
fn stash_unique_and_tablet_lookup_respects_base_and_variant() {
    let mut ninja = NinjaPrices::empty("Test");
    ninja
        .stash_by_key
        .insert("morior invictus||grand regalia".into(), 1160.0);
    ninja
        .stash_by_key
        .insert("morior invictus||runemastered grand regalia".into(), 3020.0);
    ninja
        .stash_change
        .insert("morior invictus||runemastered grand regalia".into(), 15.0);
    ninja
        .stash_by_key
        .insert("delirium tablet||normal".into(), 158.0);
    ninja
        .stash_by_key
        .insert("delirium tablet||rare".into(), 215.0);

    let base_m = parse_item_text(
        "Item Class: Body Armours\nRarity: Unique\nMorior Invictus\nGrand Regalia\n--------\nItem Level: 82\n",
    )
    .expect("morior base");
    let rm_m = parse_item_text(
        "Item Class: Body Armours\nRarity: Unique\nMorior Invictus\nRunemastered Grand Regalia\n--------\nItem Level: 82\n",
    )
    .expect("morior runemastered");
    assert_eq!(ninja.lookup_stash_item(&base_m).map(|v| v.0), Some(1160.0));
    assert_eq!(ninja.lookup_stash_item(&rm_m), Some((3020.0, Some(15.0))));

    let tab_n = parse_item_text(
        "Item Class: Tablet\nRarity: Normal\nDelirium Tablet\n--------\nItem Level: 79\n",
    )
    .expect("normal tablet");
    let tab_r = parse_item_text(
        "Item Class: Tablet\nRarity: Rare\nDelirium Tablet\n--------\nItem Level: 79\n",
    )
    .expect("rare tablet");
    assert!(tab_n.is_ninja_candidate());
    assert!(!tab_r.is_ninja_candidate());
    assert_eq!(ninja.lookup_stash_item(&tab_n).map(|v| v.0), Some(158.0));
    assert_eq!(ninja.lookup_stash_item(&tab_r).map(|v| v.0), Some(215.0));
}

#[test]
fn rate_limiter_multi_rule_headers_and_spare_tokens_and_429_status() {
    use poe2_price_core::{RateLimitStatus, RateLimiter};
    let lim = RateLimiter::search_default();
    lim.update_from_rule_headers(&[
        ("5:10:60,15:60:300", Some("2:10:0,5:60:0")),
        ("10:60:120", None),
    ]);
    match lim.status() {
        RateLimitStatus::Ready {
            spare_tokens,
            max_tokens,
        } => {
            assert_eq!(max_tokens, 4);
            assert_eq!(spare_tokens, 2);
        }
        other => panic!("expected Ready, got {:?}", other),
    }
    assert_eq!(lim.spare_tokens(), 2);

    // Reach safety ceiling (max_hits - 1 = 4) -> Throttled
    lim.update_from_rule_headers(&[("5:10:60", Some("4:10:0"))]);
    assert!(matches!(lim.status(), RateLimitStatus::Throttled { .. }));
    assert_eq!(lim.spare_tokens(), 0);

    // Explicit 429 -> RateLimited
    lim.mark_rate_limited(45);
    assert!(matches!(
        lim.status(),
        RateLimitStatus::RateLimited { retry_after_secs } if retry_after_secs >= 40
    ));
}

#[test]
fn local_listing_pool_filter_handles_explicit_pseudo_and_buyout() {
    use poe2_price_core::{filter_listing_pool, FilterRow, ItemSummary, Listing};
    let now = Utc::now();
    let mk = |id: &str, life: f64, ele: f64, buyout: BuyoutKind| Listing {
        listing_id: id.into(),
        price_amount: 10.0,
        currency: "exalted".into(),
        price_ex: Some(10.0),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(10.0),
        indexed: Some(now),
        account: id.into(),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: id.into(),
            type_line: "Ruby Ring".into(),
            ilvl: Some(78),
            mods: vec![format!("+{} to maximum Life", life as i32)],
            corrupted: false,
            rarity: Rarity::Rare,
            dps: None,
            pdps: None,
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: None,
            sockets: 0,
            socketed_items: vec![],
            implicit_mods: vec![],
            rune_mods: vec![],
            fractured_mods: vec![],
            enchant_mods: vec![],
            explicit_mods: vec![],
            fractured_tiers: vec![],
            explicit_tiers: vec![],
        },
        stat_ids: vec!["explicit.stat_life".into()],
        stat_values: vec![
            ("explicit.stat_life".into(), life),
            ("pseudo.pseudo_total_elemental_resistance".into(), ele),
            ("__life".into(), life),
        ],
        buyout_kind: buyout,
        similarity_score: 1.0,
        diff_summary: None,
    };

    let pool = vec![
        mk("a", 110.0, 75.0, BuyoutKind::InstantBuyout),
        mk("b", 80.0, 70.0, BuyoutKind::InstantBuyout),
        mk("c", 120.0, 85.0, BuyoutKind::WhisperBuyout),
    ];
    let filters = vec![
        FilterRow {
            enabled: true,
            stat_id: "explicit.stat_life".into(),
            kind: "explicit".into(),
            label: "+# to maximum Life".into(),
            value: 100.0,
            min: Some(100.0),
            max: None,
            option: None,
            affix_tag: None,
            extra_stats: vec![],
            mod_name: None,
            inverted: false,
            roll_bounds: None,
            alt_ids: vec![],
        },
        FilterRow {
            enabled: true,
            stat_id: "pseudo.pseudo_total_elemental_resistance".into(),
            kind: "pseudo".into(),
            label: "+#% total Elemental Resistance".into(),
            value: 70.0,
            min: Some(70.0),
            max: None,
            option: None,
            affix_tag: None,
            extra_stats: vec![],
            mod_name: None,
            inverted: false,
            roll_bounds: None,
            alt_ids: vec![],
        },
    ];
    let buyout_only = filter_listing_pool(&pool, &filters, true);
    assert_eq!(buyout_only.len(), 1);
    assert_eq!(buyout_only[0].listing_id, "a");

    let all_modes = filter_listing_pool(&pool, &filters, false);
    assert_eq!(all_modes.len(), 2);
}

#[test]
fn parse_listing_reads_extended_mods_magnitudes_without_scrambling() {
    use poe2_price_core::parse_listing_json;
    let mut ninja = NinjaPrices::empty("Test");
    ninja.divine_in_ex = Some(290.0);
    // Intentionally scramble explicitMods order vs extended.hashes order.
    let entry = serde_json::json!({
        "id": "mag_ring",
        "listing": {
            "fee": 100,
            "account": { "name": "trader" },
            "price": { "amount": 1.0, "currency": "divine" }
        },
        "item": {
            "name": "Scrambled Loop",
            "typeLine": "Sapphire Ring",
            "ilvl": 82,
            "rarity": "Rare",
            "explicitMods": [
                "+20% to Chaos Resistance",
                "+135 to maximum Life",
                "Adds 8 to 16 Physical Damage to Attacks"
            ],
            "extended": {
                "hashes": {
                    "explicit": [
                        ["explicit.stat_life", [0]],
                        ["explicit.stat_chaos", [1]],
                        ["explicit.stat_flat_phys", [2]]
                    ]
                },
                "mods": {
                    "explicit": [
                        { "tier": "P1", "magnitudes": [{ "hash": "explicit.stat_life", "min": "135", "max": "135" }] },
                        { "tier": "S1", "magnitudes": [{ "hash": "explicit.stat_chaos", "min": "20", "max": "20" }] },
                        { "tier": "P2", "magnitudes": [{ "hash": "explicit.stat_flat_phys", "min": "8", "max": "16" }] }
                    ]
                }
            }
        }
    });
    let l = parse_listing_json(&entry, &ninja).expect("listing");
    let get = |id: &str| l.stat_values.iter().find(|(k, _)| k == id).map(|(_, v)| *v);
    assert_eq!(get("explicit.stat_life"), Some(135.0));
    assert_eq!(get("explicit.stat_chaos"), Some(20.0));
    assert_eq!(get("explicit.stat_flat_phys"), Some(12.0));
}

#[test]
fn ring_value_aware_selection_prioritizes_flat_phys_and_skips_low_ele_and_conflict() {
    let db = StatDb::from_json_str(
        r##"{"result":[
            {"id":"pseudo","entries":[
                {"id":"pseudo.pseudo_total_elemental_resistance","text":"+#% total Elemental Resistance","type":"pseudo"},
                {"id":"pseudo.pseudo_total_chaos_resistance","text":"+#% total to Chaos Resistance","type":"pseudo"},
                {"id":"pseudo.pseudo_total_attributes","text":"+# total to Attributes","type":"pseudo"}
            ]},
            {"id":"implicit","entries":[
                {"id":"implicit.stat_all_ele","text":"+#% to all Elemental Resistances","type":"implicit"}
            ]},
            {"id":"explicit","entries":[
                {"id":"explicit.stat_life","text":"+# to maximum Life","type":"explicit"},
                {"id":"explicit.stat_phys","text":"Adds # to # Physical Damage to Attacks","type":"explicit"},
                {"id":"explicit.stat_cold","text":"Adds # to # Cold Damage to Attacks","type":"explicit"},
                {"id":"explicit.stat_fire","text":"Adds # to # Fire Damage to Attacks","type":"explicit"},
                {"id":"explicit.stat_cast","text":"#% increased Cast Speed","type":"explicit"},
                {"id":"explicit.stat_chaos","text":"+#% to Chaos Resistance","type":"explicit"},
                {"id":"explicit.stat_str","text":"+# to Strength","type":"explicit"},
                {"id":"explicit.stat_dex","text":"+# to Dexterity","type":"explicit"}
            ]}
        ]}"##,
    )
    .expect("stat db");

    // Loath Grip: Q+20% Physical, +137 Life, Adds 8-16 Phys, Adds 10-17 Cold, 30% implicit Ele Res, 19% Chaos, +28 Attr
    let loath = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nLoath Grip\nPrismatic Ring\n--------\nQuality (Physical Modifiers): +20% (augmented)\n--------\nItem Level: 56\n--------\n+10% to all Elemental Resistances (implicit)\n--------\n+137 to maximum Life\nAdds 8 to 16 Physical Damage to Attacks\nAdds 10 to 17 Cold Damage to Attacks\n+19% to Chaos Resistance\n+14 to Strength\n+14 to Dexterity\n",
    )
    .unwrap();
    let (_, lr) = build_query(
        &loath,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let enabled = |id: &str| {
        lr.iter()
            .find(|r| r.stat_id == id)
            .map(|r| r.enabled)
            .unwrap_or(false)
    };
    assert!(
        enabled("explicit.stat_phys"),
        "flat phys must be enabled on Physical-catalyzed ring"
    );
    assert!(enabled("explicit.stat_life"), "+137 Life must be enabled");
    assert!(
        enabled("explicit.stat_cold"),
        "Adds 10-17 Cold must be enabled"
    );
    assert!(
        !enabled("pseudo.pseudo_total_elemental_resistance"),
        "30% implicit-only Ele Res must NOT be enabled"
    );
    assert!(
        !enabled("pseudo.pseudo_total_attributes"),
        "+28 Attr must NOT be enabled"
    );

    // Hate Finger: 99% Ele Res, +133 Life, Adds 10-17 Phys, Adds 2-3 Fire, 15% Cast Speed
    let hate = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nHate Finger\nPrismatic Ring\n--------\nItem Level: 71\n--------\n+11% to all Elemental Resistances (implicit)\n--------\n+33% to Fire Resistance\n+33% to Cold Resistance\n+133 to maximum Life\nAdds 10 to 17 Physical Damage to Attacks\nAdds 2 to 3 Fire Damage to Attacks\n15% increased Cast Speed\n",
    )
    .unwrap();
    let (_, hr) = build_query(
        &hate,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let h_en = |id: &str| {
        hr.iter()
            .find(|r| r.stat_id == id)
            .map(|r| r.enabled)
            .unwrap_or(false)
    };
    assert!(
        h_en("pseudo.pseudo_total_elemental_resistance"),
        "99% Ele Res must be enabled"
    );
    assert!(h_en("explicit.stat_life"), "+133 Life must be enabled");
    assert!(
        h_en("explicit.stat_phys"),
        "Adds 10-17 Phys must be enabled"
    );
    assert!(
        !h_en("explicit.stat_fire"),
        "Adds 2-3 Fire must NOT be enabled"
    );
    assert!(
        h_en("explicit.stat_cast"),
        "useful Cast Speed should remain eligible on a mixed ring"
    );
}

#[test]
fn filters_loosened_vs_live_detects_uncheck_and_min_drop() {
    use poe2_price_core::{filters_loosened_vs_live, FilterRow};
    let live = vec![FilterRow {
        stat_id: "explicit.stat_life".into(),
        label: "+# to maximum Life".into(),
        value: 130.0,
        min: Some(115.0),
        max: Some(140.0),
        option: None,
        enabled: true,
        kind: "explicit".into(),
        affix_tag: None,
        extra_stats: vec![],
        mod_name: None,
        inverted: false,
        roll_bounds: None,
        alt_ids: vec![],
    }];
    let mut tighter = live.clone();
    tighter[0].min = Some(125.0);
    tighter[0].max = Some(135.0);
    assert!(!filters_loosened_vs_live(&live, &tighter));

    let mut unchecked = live.clone();
    unchecked[0].enabled = false;
    assert!(filters_loosened_vs_live(&live, &unchecked));

    let mut lower_min = live.clone();
    lower_min[0].min = Some(100.0);
    assert!(filters_loosened_vs_live(&live, &lower_min));

    let mut uncapped_max = live.clone();
    uncapped_max[0].max = None;
    assert!(filters_loosened_vs_live(&live, &uncapped_max));
}

#[test]
fn format_price_tooltip_shows_ex_chaos_and_divine() {
    use poe2_price_core::{format_price_tooltip, format_range_tooltip};
    let tip = format_price_tooltip(290.0, Some(290.0), Some(12.0));
    assert!(tip.contains("Exalted: 290 ex"), "got: {}", tip);
    assert!(tip.contains("Chaos: 24.2 c"), "got: {}", tip);
    assert!(tip.contains("Divine: 1.00 div"), "got: {}", tip);

    let rtip = format_range_tooltip(145.0, 290.0, Some(290.0), Some(12.0));
    assert!(rtip.contains("Exalted: 145 ex – 290 ex"), "got: {}", rtip);
    assert!(rtip.contains("Chaos: 12.1 c – 24.2 c"), "got: {}", rtip);
    assert!(
        rtip.contains("Divine: 0.50 div – 1.00 div"),
        "got: {}",
        rtip
    );

    assert_eq!(format_price_tooltip(0.0, Some(290.0), Some(12.0)), "");
}

#[test]
fn ele_res_selection_distinguishes_implicit_only_vs_explicit_single_res_and_low_tier() {
    let db = StatDb::from_json_str(
        r##"{"result":[
            {"id":"pseudo","entries":[
                {"id":"pseudo.pseudo_total_elemental_resistance","text":"+#% total Elemental Resistance","type":"pseudo"}
            ]},
            {"id":"implicit","entries":[
                {"id":"implicit.stat_all_ele","text":"+#% to all Elemental Resistances","type":"implicit"}
            ]},
            {"id":"explicit","entries":[
                {"id":"explicit.stat_life","text":"+# to maximum Life","type":"explicit"},
                {"id":"explicit.stat_phys","text":"Adds # to # Physical Damage to Attacks","type":"explicit"},
                {"id":"explicit.stat_cold","text":"Adds # to # Cold Damage to Attacks","type":"explicit"},
                {"id":"explicit.stat_fire_res","text":"+#% to Fire Resistance","type":"explicit"},
                {"id":"explicit.stat_cold_res","text":"+#% to Cold Resistance","type":"explicit"}
            ]}
        ]}"##,
    )
    .expect("stat db");

    // 1. Iron Ring with explicit T1 +40% Fire Res + Life + Flat Phys -> all 3 enabled.
    let iron = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nEmber Band\nIron Ring\n--------\nItem Level: 80\n--------\n+110 to maximum Life\nAdds 10 to 18 Physical Damage to Attacks\n+40% to Fire Resistance\n",
    )
    .unwrap();
    let (_, ir) = build_query(
        &iron,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let en = |rows: &[poe2_price_core::FilterRow], id: &str| {
        rows.iter()
            .find(|r| r.stat_id == id)
            .map(|r| r.enabled)
            .unwrap_or(false)
    };
    assert!(
        en(&ir, "pseudo.pseudo_total_elemental_resistance"),
        "explicit +40% Fire Res must enable pseudo Ele Res"
    );
    assert!(en(&ir, "explicit.stat_life"));
    assert!(en(&ir, "explicit.stat_phys"));

    // 2. Prismatic Ring with ONLY implicit +10% all res (30%) -> pseudo Ele Res disabled.
    let pris = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nPrism Band\nPrismatic Ring\n--------\nItem Level: 80\n--------\n+10% to all Elemental Resistances (implicit)\n--------\n+137 to maximum Life\nAdds 8 to 16 Physical Damage to Attacks\nAdds 10 to 17 Cold Damage to Attacks\n",
    )
    .unwrap();
    let (_, pr) = build_query(
        &pris,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    assert!(
        !en(&pr, "pseudo.pseudo_total_elemental_resistance"),
        "implicit-only Ele Res must NOT auto-enable"
    );

    // 3. Rare ring with dead T7 +14% Cold Res -> pseudo Ele Res disabled.
    let low = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nWeak Band\nIron Ring\n--------\nItem Level: 75\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 1) }\n+120 to maximum Life\n{ Prefix Modifier \"Flaring\" (Tier: 1) }\nAdds 10 to 18 Physical Damage to Attacks\n{ Suffix Modifier \"of the Inuit\" (Tier: 7) }\n+14% to Cold Resistance\n",
    )
    .unwrap();
    let (_, lr) = build_query(
        &low,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    assert!(
        !en(&lr, "pseudo.pseudo_total_elemental_resistance"),
        "dead T7 +14% Cold Res must NOT auto-enable"
    );
}

#[test]
fn rate_limiter_matches_rules_pads_conservatively_and_resyncs_downward() {
    use poe2_price_core::{RateLimitStatus, RateLimiter};
    let lim = RateLimiter::search_default();

    // Reordered rules: server reports 2 hits on the 60s window and 4 hits on the 10s window.
    lim.update_from_rule_headers(&[("15:60:300,5:10:60", Some("2:60:0,4:10:0"))]);
    assert_eq!(lim.spare_tokens(), 0);
    let wait_before = lim.current_wait().expect("should be throttled at 4/5");
    // Missing server-reported hits are padded conservatively at `now` (no backdating).
    assert!(
        wait_before >= std::time::Duration::from_secs(10),
        "expected conservative wait >= 10s, got {:?}",
        wait_before
    );

    // Server later reports fewer hits (1/5) — we MUST NOT pop local hit reservations
    // because delayed/out-of-order responses can under-report active hits and cause 429 cascades.
    lim.update_from_rule_headers(&[("5:10:60,15:60:300", Some("1:10:0,2:60:0"))]);
    assert_eq!(lim.spare_tokens(), 0);
    assert!(lim.estimate_wait(1).unwrap() >= std::time::Duration::from_secs(9));

    // Small rule with max_hits <= 3 uses full capacity (no -1 subtraction).
    lim.update_from_rule_headers(&[("2:10:60", Some("1:10:0"))]);
    match lim.status() {
        RateLimitStatus::Ready {
            spare_tokens,
            max_tokens,
        } => {
            assert_eq!(max_tokens, 2);
            assert_eq!(spare_tokens, 1);
        }
        other => panic!("expected Ready for 1/2 small rule, got {:?}", other),
    }
}

#[test]
fn rate_limiter_persists_active_hits_and_429_across_restart() {
    use poe2_price_core::{RateLimitStatus, RateLimiter};
    let lim = RateLimiter::search_default();
    lim.update_from_rule_headers(&[("5:10:60,15:60:300", Some("2:10:0,5:60:0"))]);
    lim.mark_rate_limited(120);

    let snap = lim.export_snapshot();
    let json = serde_json::to_string(&snap).expect("serialize snapshot");
    let restored_snap: poe2_price_core::RateLimiterSnapshot =
        serde_json::from_str(&json).expect("deserialize snapshot");

    let lim2 = RateLimiter::search_default();
    lim2.import_snapshot(&restored_snap);
    match lim2.status() {
        RateLimitStatus::RateLimited { retry_after_secs } => {
            assert!(
                retry_after_secs >= 115,
                "expected ~120s lock, got {}",
                retry_after_secs
            );
        }
        other => panic!("expected RateLimited after import, got {:?}", other),
    }
    let summary = lim2.debug_rules_summary();
    assert!(
        summary.contains("2/5:10s"),
        "unexpected summary: {}",
        summary
    );
    assert!(
        summary.contains("5/15:60s"),
        "unexpected summary: {}",
        summary
    );
    assert!(summary.contains("429:"), "unexpected summary: {}", summary);
}

#[test]
fn rate_limiter_soft_wait_succeeds_while_hard_429_fails_fast() {
    use poe2_price_core::{RateLimitStatus, RateLimiter, RateRule};
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();

    // Soft pacing: 1 hit per 150ms window -> second acquire waits smoothly and succeeds.
    let soft = RateLimiter::new(
        "test",
        vec![RateRule {
            max_hits: 1,
            window: std::time::Duration::from_millis(150),
            penalty: std::time::Duration::from_secs(10),
        }],
    );
    rt.block_on(async {
        soft.acquire_or_fail_fast(std::time::Duration::from_secs(2))
            .await
            .expect("first slot immediate");
        let t0 = std::time::Instant::now();
        soft.acquire_or_fail_fast(std::time::Duration::from_secs(2))
            .await
            .expect("second slot should wait softly and succeed");
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(120),
            "expected smooth wait"
        );
    });

    // Hard 429 fails fast immediately even when max_stall is large.
    soft.mark_rate_limited(30);
    assert!(matches!(soft.status(), RateLimitStatus::RateLimited { .. }));
    let t0 = std::time::Instant::now();
    let res = rt.block_on(soft.acquire_or_fail_fast(std::time::Duration::from_secs(10)));
    assert!(res.is_err());
    assert!(res.unwrap_err() >= 25);
    assert!(t0.elapsed() < std::time::Duration::from_millis(200));
}

#[test]
fn trade_client_two_layer_cache_reuses_search_and_listing_ids() {
    use poe2_price_core::{ItemSummary, Listing, SearchResult, TradeClient};
    let client = TradeClient::new().expect("trade client");
    let query = serde_json::json!({ "query": { "type": "Iron Ring" } });
    let sr = SearchResult {
        id: "abc123".to_string(),
        total: 2,
        ids: vec!["id_1".to_string(), "id_2".to_string()],
        inexact: false,
    };
    client.cache_search_result("TestLeague", &query, sr.clone());
    let hit = client
        .get_cached_search("TestLeague", &query)
        .expect("search cache hit");
    assert_eq!(hit.id, "abc123");
    assert!(client.get_cached_search("OtherLeague", &query).is_none());

    let mk_listing = |id: &str, ex: f64| Listing {
        listing_id: id.to_string(),
        price_amount: ex,
        currency: "exalted".to_string(),
        price_ex: Some(ex),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(ex),
        indexed: Some(Utc::now()),
        account: "acc".to_string(),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: "Ring".to_string(),
            type_line: "Iron Ring".to_string(),
            ilvl: Some(80),
            mods: vec![],
            corrupted: false,
            rarity: Rarity::Rare,
            dps: None,
            pdps: None,
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: None,
            sockets: 0,
            socketed_items: vec![],
            implicit_mods: vec![],
            rune_mods: vec![],
            fractured_mods: vec![],
            enchant_mods: vec![],
            explicit_mods: vec![],
            fractured_tiers: vec![],
            explicit_tiers: vec![],
        },
        stat_ids: vec![],
        stat_values: vec![],
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_score: 1.0,
        diff_summary: None,
    };
    client.cache_listings(&[mk_listing("id_1", 10.0)]);
    assert_eq!(
        client.get_cached_listing("id_1").and_then(|l| l.price_ex),
        Some(10.0)
    );
    assert!(client.get_cached_listing("id_2").is_none());
}

#[test]
fn item_mod_and_filter_row_carry_prefix_suffix_tier_tags() {
    let db = StatDb::from_json_str(
        r#"{
          "result": [
            { "id": "pseudo", "entries": [
              { "id": "pseudo.pseudo_total_elemental_resistance", "text": "+#% total Elemental Resistance", "type": "pseudo" }
            ]},
            { "id": "explicit", "entries": [
              { "id": "explicit.stat_life", "text": "+# to maximum Life", "type": "explicit" },
              { "id": "explicit.stat_fire_res", "text": "+#% to Fire Resistance", "type": "explicit" }
            ]}
          ]
        }"#,
    )
    .expect("stat db");

    let raw = "Item Class: Rings\nRarity: Rare\nDoom Loop\nIron Ring\n--------\nItem Level: 80\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 1) }\n+130(120-139) to maximum Life\n{ Suffix Modifier \"of the Phoenix\" (Tier: 3) }\n+38(36-40)% to Fire Resistance\n";
    let item = parse_item_text(raw).unwrap();
    let tags: Vec<Option<String>> = item.mods.iter().map(|m| m.affix_tier_tag()).collect();
    assert_eq!(tags, vec![Some("P1".to_string()), Some("S3".to_string())]);

    let cfg = SearchConfig {
        use_pseudo: false,
        ..SearchConfig::default()
    };
    let (_, rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);
    let life_row = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_life")
        .unwrap();
    let fire_row = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_fire_res")
        .unwrap();
    assert_eq!(life_row.affix_tag.as_deref(), Some("P1"));
    assert_eq!(fire_row.affix_tag.as_deref(), Some("S3"));
}

#[test]
fn parse_listing_extracts_explicit_and_fractured_tier_tags() {
    use poe2_price_core::parse_listing_json;
    let ninja = NinjaPrices::default();

    // v1 format using extended.hashes + extended.mods (including hybrid P1+P3).
    let v1 = serde_json::json!({
        "id": "v1_item",
        "listing": {
            "price": { "amount": 5, "currency": "divine" },
            "fee": 100,
            "account": { "name": "seller" }
        },
        "item": {
            "name": "Soul Grip",
            "typeLine": "Iron Ring",
            "ilvl": 82,
            "fracturedMods": ["+140 to maximum Life"],
            "explicitMods": [
                "+120 to Armour and +30% to Fire Resistance",
                "+40% to Cold Resistance"
            ],
            "extended": {
                "hashes": {
                    "fractured": [["fractured.stat_life", [0]]],
                    "explicit": [
                        ["explicit.stat_hybrid", [0, 1]],
                        ["explicit.stat_cold", [2]]
                    ]
                },
                "mods": {
                    "fractured": [{ "tier": "P1" }],
                    "explicit": [
                        { "tier": "P1" },
                        { "tier": "P3" },
                        { "tier": "S2" }
                    ]
                }
            }
        }
    });
    let l1 = parse_listing_json(&v1, &ninja).expect("v1 listing");
    assert_eq!(
        l1.item_summary.fractured_tiers,
        vec![Some("P1".to_string())]
    );
    assert_eq!(
        l1.item_summary.explicit_tiers,
        vec![Some("P1+P3".to_string()), Some("S2".to_string())]
    );

    // v2 format using inline mod objects `{ description, mods: [{ tier }] }`.
    let v2 = serde_json::json!({
        "id": "v2_item",
        "listing": {
            "price": { "amount": 20, "currency": "exalted" },
            "fee": 50,
            "account": { "name": "seller2" }
        },
        "item": {
            "name": "Storm Band",
            "typeLine": "Ruby Ring",
            "ilvl": 79,
            "explicitMods": [
                { "description": "+41% to Lightning Resistance", "mods": [{ "tier": "S2" }] },
                { "description": "+90 to maximum Mana", "mods": [{ "tier": "P4" }] }
            ]
        }
    });
    let l2 = parse_listing_json(&v2, &ninja).expect("v2 listing");
    assert_eq!(
        l2.item_summary.explicit_tiers,
        vec![Some("S2".to_string()), Some("P4".to_string())]
    );
}

#[test]
fn safe_auto_skip_guards_never_skip_chase_mods_t1_or_expensive_uniques() {
    use poe2_price_core::{is_safe_auto_skip_trash, is_safe_auto_skip_unique, triage_item};

    // Low-tier junk rare -> safe to skip.
    let junk = parse_item_text(
        "Item Class: Boots\nRarity: Rare\nDull Boots\nStraw Sandals\n--------\nItem Level: 42\n--------\n{ Prefix Modifier \"Hale\" (Tier: 7) }\n+12 to maximum Life\n{ Suffix Modifier \"of the Fox\" (Tier: 6) }\n+8 to Dexterity\n",
    )
    .unwrap();
    let junk_tr = triage_item(&junk);
    assert!(is_safe_auto_skip_trash(&junk, &junk_tr, 2.0));
    // High ML estimate blocks skip.
    assert!(!is_safe_auto_skip_trash(&junk, &junk_tr, 25.0));

    // Rare with +1 to skills NEVER skips even if triage score were forced low.
    let skills = parse_item_text(
        "Item Class: Gloves\nRarity: Rare\nGrip\nRawhide Gloves\n--------\nItem Level: 45\n--------\n+1 to Level of all Melee Skills\n",
    )
    .unwrap();
    let mut forced_trash = triage_item(&skills);
    forced_trash.badge = poe2_price_core::TriageBadge::Trash;
    forced_trash.score = 20;
    assert!(!is_safe_auto_skip_trash(&skills, &forced_trash, 1.0));

    // Rare with T2 mod NEVER skips.
    let t2 = parse_item_text(
        "Item Class: Boots\nRarity: Rare\nStep\nStraw Sandals\n--------\nItem Level: 50\n--------\n{ Prefix Modifier \"Tiered\" (Tier: 2) }\n+18 to maximum Life\n",
    )
    .unwrap();
    assert!(!is_safe_auto_skip_trash(&t2, &forced_trash, 1.0));

    // Unique: cheap average roll skips; top-25% roll, 2 sockets, corrupted, or expensive NEVER skip.
    let avg_u = parse_item_text(
        "Item Class: Boots\nRarity: Unique\nWanderlust\nWrapped Sandals\n--------\nItem Level: 35\n--------\n17(15-20)% increased Movement Speed\n",
    )
    .unwrap();
    assert!(is_safe_auto_skip_unique(&avg_u, 10.0, Some(280.0)));
    assert!(!is_safe_auto_skip_unique(&avg_u, 150.0, Some(280.0)));

    let high_u = parse_item_text(
        "Item Class: Boots\nRarity: Unique\nWanderlust\nWrapped Sandals\n--------\nItem Level: 35\n--------\n20(15-20)% increased Movement Speed\n",
    )
    .unwrap();
    assert!(!is_safe_auto_skip_unique(&high_u, 10.0, Some(280.0)));

    let two_sock_u = parse_item_text(
        "Item Class: Boots\nRarity: Unique\nWanderlust\nWrapped Sandals\n--------\nSockets: S S\n--------\nItem Level: 35\n--------\n16(15-20)% increased Movement Speed\n",
    )
    .unwrap();
    assert!(!is_safe_auto_skip_unique(&two_sock_u, 10.0, Some(280.0)));
}

#[test]
fn build_relaxed_filters_widens_bounds_and_drops_lowest_weight() {
    use poe2_price_core::{FilterRow, PriceEngine};
    let ring = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nTest Ring\nIron Ring\n--------\nItem Level: 75\n--------\n+100 to maximum Life\n+40% to Fire Resistance\n+12 to Light Radius\n",
    )
    .unwrap();
    let cur = vec![
        FilterRow {
            stat_id: "explicit.stat_life".into(),
            label: "+# to maximum Life".into(),
            value: 100.0,
            min: Some(90.0),
            max: Some(115.0),
            option: None,
            enabled: true,
            kind: "explicit".into(),
            affix_tag: Some("P2".into()),
            extra_stats: vec![],
            mod_name: None,
            inverted: false,
            roll_bounds: None,
            alt_ids: vec![],
        },
        FilterRow {
            stat_id: "explicit.stat_fire".into(),
            label: "+#% to Fire Resistance".into(),
            value: 40.0,
            min: Some(36.0),
            max: Some(42.0),
            option: None,
            enabled: true,
            kind: "explicit".into(),
            affix_tag: Some("S2".into()),
            extra_stats: vec![],
            mod_name: None,
            inverted: false,
            roll_bounds: None,
            alt_ids: vec![],
        },
        FilterRow {
            stat_id: "explicit.stat_light".into(),
            label: "+# to Light Radius".into(),
            value: 12.0,
            min: Some(10.0),
            max: Some(15.0),
            option: None,
            enabled: true,
            kind: "explicit".into(),
            affix_tag: Some("S4".into()),
            extra_stats: vec![],
            mod_name: None,
            inverted: false,
            roll_bounds: None,
            alt_ids: vec![],
        },
    ];
    let relaxed = PriceEngine::build_relaxed_filters(&ring, &cur).expect("should relax");
    assert!(
        relaxed[0].max.is_none(),
        "non-discrete max should be uncapped"
    );
    assert!(relaxed[0].min.unwrap() < 90.0, "min should widen downward");
    assert!(
        !relaxed[2].enabled,
        "lowest-weight Light Radius mod should drop"
    );
}

#[test]
fn trade_client_persists_variable_ttl_cache_across_restart() {
    use poe2_price_core::{ItemSummary, Listing, SearchResult, TradeClient, CACHE_TTL_LONG};
    let dir = std::env::temp_dir().join(format!(
        "poe2_trade_cache_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let c1 = TradeClient::with_options(Some(dir.clone()), None).expect("c1");
    let q = serde_json::json!({ "query": { "type": "Heavy Belt" } });
    c1.cache_search_result_with_ttl(
        "TestLeague",
        &q,
        SearchResult {
            id: "s45".into(),
            total: 1,
            ids: vec!["lst_45".into()],
            inexact: false,
        },
        CACHE_TTL_LONG,
    );
    c1.cache_listings_with_ttl(
        &[Listing {
            listing_id: "lst_45".into(),
            price_amount: 3.0,
            currency: "divine".into(),
            price_ex: Some(800.0),
            socketable_value_ex: 0.0,
            adjusted_price_ex: Some(800.0),
            indexed: Some(Utc::now()),
            account: "seller".into(),
            seller_status: SellerStatus::Online,
            item_summary: ItemSummary {
                name: "".into(),
                type_line: "Heavy Belt".into(),
                ilvl: Some(82),
                mods: vec![],
                corrupted: false,
                rarity: Rarity::Normal,
                dps: None,
                pdps: None,
                edps: None,
                ar: None,
                ev: None,
                es: None,
                spirit: None,
                icon: None,
                quality: None,
                sockets: 0,
                socketed_items: vec![],
                implicit_mods: vec![],
                rune_mods: vec![],
                fractured_mods: vec![],
                enchant_mods: vec![],
                explicit_mods: vec![],
                fractured_tiers: vec![],
                explicit_tiers: vec![],
            },
            stat_ids: vec![],
            stat_values: vec![],
            buyout_kind: BuyoutKind::InstantBuyout,
            similarity_score: 1.0,
            diff_summary: None,
        }],
        CACHE_TTL_LONG,
    );

    let c2 = TradeClient::with_options(Some(dir.clone()), None).expect("c2");
    assert_eq!(
        c2.get_cached_search("TestLeague", &q).map(|s| s.id),
        Some("s45".to_string())
    );
    assert_eq!(
        c2.get_cached_listing("lst_45").map(|l| l.price_amount),
        Some(3.0)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hybrid_fractured_weapon_mod_appears_in_filters_with_tier_tag() {
    let db = StatDb::from_json_str(
        r##"{
          "result": [
            { "id": "implicit", "entries": [
              { "id": "implicit.stat_range", "text": "#% increased Melee Strike Range with this weapon", "type": "implicit" }
            ]},
            { "id": "explicit", "entries": [
              { "id": "explicit.stat_phys_pct", "text": "#% increased Physical Damage", "type": "explicit" },
              { "id": "explicit.stat_acc", "text": "+# to Accuracy Rating", "type": "explicit" },
              { "id": "explicit.stat_ele_atk", "text": "#% increased Elemental Damage with Attacks", "type": "explicit" },
              { "id": "explicit.stat_flat_phys", "text": "Adds # to # Physical Damage", "type": "explicit" },
              { "id": "explicit.stat_mana_kill", "text": "Gain # Mana per enemy killed", "type": "explicit" },
              { "id": "explicit.stat_melee_lvl", "text": "+# to Level of all Melee Skills", "type": "explicit" },
              { "id": "explicit.stat_as", "text": "#% increased Attack Speed", "type": "explicit" }
            ]}
          ]
        }"##,
    )
    .expect("stat db");

    let raw = r#"Item Class: Two Hand Swords
Rarity: Rare
Fate Beak
Greatsword
--------
Quality: +20% (augmented)
Physical Damage: 196-461 (augmented)
Critical Hit Chance: 7.50%
Attacks per Second: 1.10 (augmented)
--------
Requires: Level 73, 171 (augmented) Str, 62 (augmented) Dex
--------
Sockets: S S 
--------
Item Level: 81
--------
36% increased Physical Damage (rune)
--------
{ Implicit Modifier — Attack }
25% increased Melee Strike Range with this weapon
--------
{ Fractured Prefix Modifier "Conqueror's" (Tier: 3) — Damage, Physical, Attack }
61(55-64)% increased Physical Damage
+126(124-149) to Accuracy Rating
{ Prefix Modifier "Devastating" (Tier: 1) — Damage, Elemental, Fire, Cold, Lightning }
129(120-139)% increased Elemental Damage with Attacks
{ Desecrated Prefix Modifier "Glinting" (Tier: 9) — Damage, Physical, Attack }
Adds 2(2-3) to 5(5-7) Physical Damage
{ Fractured Suffix Modifier "of Assimilation" (Tier: 1) — Mana }
Gain 37(36-45) Mana per enemy killed
{ Suffix Modifier "of Conflict" (Tier: 3) — Attack }
+3 to Level of all Melee Skills
{ Suffix Modifier "of Ease" (Tier: 7) — Attack, Speed }
10(8-10)% increased Attack Speed
--------
Fractured Item"#;

    let item = parse_item_text(raw).unwrap();
    let (_, rows) = build_query(
        &item,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );

    let phys = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_phys_pct")
        .expect("hybrid % increased Physical Damage must appear");
    assert_eq!(phys.value, 61.0);
    assert_eq!(phys.affix_tag.as_deref(), Some("P3"));
    assert_eq!(phys.mod_name.as_deref(), Some("Conqueror's"));
    assert_eq!(phys.extra_stats.len(), 1);
    assert_eq!(phys.extra_stats[0].stat_id, "explicit.stat_acc");
    assert_eq!(phys.extra_stats[0].value, 126.0);

    for id in [
        "explicit.stat_ele_atk",
        "explicit.stat_flat_phys",
        "explicit.stat_mana_kill",
        "explicit.stat_melee_lvl",
        "explicit.stat_as",
    ] {
        assert!(rows.iter().any(|r| r.stat_id == id), "missing {}", id);
    }

    // Pure + hybrid % increased Physical Damage merge into one summed FilterRow with combined tag
    // and detach Accuracy into its own row.
    let combined_raw = "Item Class: Two Hand Swords\nRarity: Rare\nIron Edge\nGreatsword\n--------\nItem Level: 81\n--------\n{ Prefix Modifier \"Bloodthirsty\" (Tier: 4) }\n110(110-134)% increased Physical Damage\n{ Fractured Prefix Modifier \"Conqueror's\" (Tier: 3) }\n61(55-64)% increased Physical Damage\n+126(124-149) to Accuracy Rating\n";
    let c_item = parse_item_text(combined_raw).unwrap();
    let (_, c_rows) = build_query(
        &c_item,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let c_phys = c_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_phys_pct")
        .expect("merged phys row");
    assert_eq!(c_phys.value, 171.0);
    assert_eq!(c_phys.affix_tag.as_deref(), Some("P4+P3"));
    assert_eq!(
        c_rows
            .iter()
            .filter(|r| r.stat_id == "explicit.stat_phys_pct")
            .count(),
        1
    );
    assert!(c_rows
        .iter()
        .any(|r| r.stat_id == "explicit.stat_acc" && r.value == 126.0));
}

#[test]
fn dictators_magic_maul_groups_hybrid_uses_tier_floor_and_skips_junk_t1() {
    let db = StatDb::from_json_str(
        r##"{
          "result": [
            { "id": "explicit", "entries": [
              { "id": "explicit.stat_phys_pct", "text": "#% increased Physical Damage", "type": "explicit" },
              { "id": "explicit.stat_acc", "text": "+# to Accuracy Rating", "type": "explicit" },
              { "id": "explicit.stat_attr_req", "text": "#% increased Attribute Requirements", "type": "explicit" }
            ]}
          ]
        }"##,
    )
    .expect("stat db");

    let raw = r#"Item Class: Two Hand Maces
Rarity: Magic
Dictator's Sacred Maul of the Proficient
--------
Physical Damage: 123-256 (augmented)
Critical Hit Chance: 5.00%
Attacks per Second: 1.20
--------
Requires: Level 72, 144 (augmented) Str
--------
Item Level: 81
--------
{ Prefix Modifier "Dictator's" (Tier: 1) — Damage, Physical, Attack }
78(75-79)% increased Physical Damage
+199(175-200) to Accuracy Rating
{ Suffix Modifier "of the Proficient" (Tier: 1) }
35% reduced Attribute Requirements"#;

    let item = parse_item_text(raw).unwrap();
    let (query, rows) = build_query(
        &item,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );

    // Unified hybrid Dictator's row with exact T1 floors (75, 175).
    let dict = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_phys_pct")
        .expect("unified Dictator's row");
    assert_eq!(dict.affix_tag.as_deref(), Some("P1"));
    assert_eq!(dict.mod_name.as_deref(), Some("Dictator's"));
    assert_eq!(dict.value, 78.0);
    assert_eq!(dict.min, Some(75.0));
    assert!(dict.enabled);
    assert_eq!(dict.extra_stats.len(), 1);
    assert_eq!(dict.extra_stats[0].stat_id, "explicit.stat_acc");
    assert_eq!(dict.extra_stats[0].value, 199.0);
    assert_eq!(dict.extra_stats[0].min, Some(175.0));
    assert!(!rows.iter().any(|r| r.stat_id == "explicit.stat_acc"));

    // Dead T1 reduced Attribute Requirements must stay unchecked on crafting base.
    let attr_req = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_attr_req")
        .expect("reduced attribute requirements row");
    assert!(
        !attr_req.enabled,
        "junk T1 mod must NOT auto-check on crafting base"
    );

    // Trade2 JSON emits BOTH component stats with exact T1 floors.
    let filters = query
        .pointer("/query/stats/0/filters")
        .and_then(|v| v.as_array())
        .expect("stats filters array");
    let phys_f = filters
        .iter()
        .find(|f| f.get("id").and_then(|v| v.as_str()) == Some("explicit.stat_phys_pct"))
        .expect("phys filter in JSON");
    assert_eq!(
        phys_f.pointer("/value/min").and_then(|v| v.as_f64()),
        Some(75.0)
    );
    let acc_f = filters
        .iter()
        .find(|f| f.get("id").and_then(|v| v.as_str()) == Some("explicit.stat_acc"))
        .expect("acc filter in JSON");
    assert_eq!(
        acc_f.pointer("/value/min").and_then(|v| v.as_f64()),
        Some(175.0)
    );
}

#[test]
fn crafting_base_classification_follows_poe2_endgame_rules() {
    // 1. Corruption Shroud: 4-mod iLvl 81 Rare chest with bricked P1 Thorns -> WearableRare.
    let thorns_chest = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nCorruption Shroud\nWarlord Cuirass\n--------\nItem Level: 81\n--------\n{ Prefix Modifier \"Thorny\" (Tier: 1) }\n139 to 214 Physical Thorns damage\n{ Prefix Modifier \"Armoured\" (Tier: 2) }\n92% increased Armour and Energy Shield\n{ Suffix Modifier \"of the Walrus\" (Tier: 3) }\n+35% to Cold Resistance\n{ Suffix Modifier \"of Restoring\" (Tier: 3) }\n25.3 Life Regeneration per second\n",
    )
    .unwrap();
    assert_eq!(classify_item(&thorns_chest), ItemRoute::WearableRare);

    // 2. Clean 4-mod iLvl 82 Rare chest (no dead mods, 2 good T1/T2 + open prefix) -> CraftingBase.
    let clean_chest = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nAegis Plate\nWarlord Cuirass\n--------\nItem Level: 82\n--------\n{ Prefix Modifier \"Impenetrable\" (Tier: 1) }\n110% increased Armour and Energy Shield\n{ Prefix Modifier \"Vigorous\" (Tier: 2) }\n+140 to maximum Life\n{ Suffix Modifier \"of the Phoenix\" (Tier: 1) }\n+44% to Fire Resistance\n{ Suffix Modifier \"of the Walrus\" (Tier: 3) }\n+35% to Cold Resistance\n",
    )
    .unwrap();
    assert_eq!(classify_item(&clean_chest), ItemRoute::CraftingBase);

    // 3. Low-iLvl Magic ring with ONLY T1 reduced Attribute Requirements -> WearableRare.
    let junk_magic = parse_item_text(
        "Item Class: Rings\nRarity: Magic\nIron Ring of the Proficient\n--------\nItem Level: 70\n--------\n{ Suffix Modifier \"of the Proficient\" (Tier: 1) }\n35% reduced Attribute Requirements\n",
    )
    .unwrap();
    assert_eq!(classify_item(&junk_magic), ItemRoute::WearableRare);

    // 4. Corrupted Normal / Magic items are never CraftingBases.
    let corr_normal = parse_item_text(
        "Item Class: Belts\nRarity: Normal\nHeavy Belt\n--------\nItem Level: 82\n--------\nCorrupted\n",
    )
    .unwrap();
    assert_eq!(classify_item(&corr_normal), ItemRoute::WearableRare);

    // 5. Fractured desirable T1 mod overrides a dead suffix -> CraftingBase.
    let frac_sword = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nEdge\nGreatsword\n--------\nItem Level: 82\n--------\n{ Fractured Prefix Modifier \"Merciless\" (Tier: 1) }\n175% increased Physical Damage\n{ Prefix Modifier \"Flat\" (Tier: 3) }\nAdds 20 to 35 Physical Damage\n{ Suffix Modifier \"of Light\" (Tier: 1) }\n15% increased Light Radius\n{ Suffix Modifier \"of Ease\" (Tier: 5) }\n14% increased Attack Speed\n--------\nFractured Item\n",
    )
    .unwrap();
    assert_eq!(classify_item(&frac_sword), ItemRoute::CraftingBase);
}

#[test]
fn harvest_slice_queries_use_securable_and_alternate_sort_modes() {
    use poe2_price_core::build_harvest_slice_query;
    let mut saw_twosword = false;
    let mut saw_twomace = false;

    for idx in 0..28 {
        let (class, is_price_sorted, q) = build_harvest_slice_query(idx);
        assert_eq!(
            q.pointer("/query/status/option").and_then(|v| v.as_str()),
            Some("securable"),
            "slice {} ({}) must use securable",
            idx,
            class
        );
        if idx < 14 {
            assert!(
                !is_price_sorted,
                "pass 0 slice {} must not be price-sorted",
                idx
            );
            assert_eq!(
                q.pointer("/sort/indexed").and_then(|v| v.as_str()),
                Some("desc")
            );
        } else {
            assert!(is_price_sorted, "pass 1 slice {} must be price-sorted", idx);
            assert_eq!(
                q.pointer("/sort/price").and_then(|v| v.as_str()),
                Some("asc")
            );
            assert_eq!(
                q.pointer("/query/filters/trade_filters/filters/price/min")
                    .and_then(|v| v.as_i64()),
                Some(5)
            );
        }
        let cat = q
            .pointer("/query/filters/type_filters/filters/category/option")
            .and_then(|v| v.as_str());
        if class == "Two Hand Swords" && cat == Some("weapon.twosword") {
            saw_twosword = true;
        }
        if class == "Two Hand Maces" && cat == Some("weapon.twomace") {
            saw_twomace = true;
        }
    }
    assert!(saw_twosword, "expected Two Hand Swords slice");
    assert!(saw_twomace, "expected Two Hand Maces slice");
}

#[test]
fn can_background_harvest_gates_on_poesessid_activity_and_tokens() {
    use poe2_price_core::{
        KnnPredictor, NinjaPrices, PriceEngine, PriceThresholds, SearchConfig, StatDb, TradeClient,
    };
    let tmp = std::env::temp_dir().join(format!("poe2_harvest_gate_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let trade = std::sync::Arc::new(TradeClient::with_options(None, None).unwrap());
    let db = StatDb::from_json_str(r#"{"result":[]}"#).unwrap();
    let eng = PriceEngine::new(
        trade,
        db,
        NinjaPrices::empty("Test"),
        KnnPredictor::load(tmp.join("obs.jsonl")),
        "Test".into(),
        SearchConfig::default(),
        PriceThresholds::default(),
        10,
        tmp.clone(),
    );

    assert!(
        !eng.can_background_harvest(),
        "unsigned client must never harvest"
    );
    eng.trade
        .set_poesessid(Some("test_session_id_12345".into()));
    assert!(
        eng.can_background_harvest(),
        "signed-in idle client with cold-start slot should allow initial probe"
    );
    eng.mark_user_activity();
    assert!(
        !eng.can_background_harvest(),
        "active user session must pause background harvesting"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn parse_build_index_state_extracts_league_ascendancy_shares() {
    use poe2_price_core::parse_build_index_state;
    let json: serde_json::Value = serde_json::from_str(
        r#"{
            "leagueBuilds": [
                {
                    "leagueName": "HC Conquerors of Wraeclast",
                    "leagueUrl": "conquerorsofwraeclasthc",
                    "total": 4500,
                    "hardcore": true,
                    "frozen": false,
                    "statistics": [{ "class": "Titan", "percentage": 50.0, "trend": 1 }]
                },
                {
                    "leagueName": "Conquerors of Wraeclast",
                    "leagueUrl": "conquerorsofwraeclast",
                    "total": 124030,
                    "hardcore": false,
                    "frozen": false,
                    "statistics": [
                        { "class": "Master at Arms", "percentage": 23.14, "trend": -1 },
                        { "class": "Acolyte of Chayula", "percentage": 14.01, "trend": -1 },
                        { "class": "Infiltrator", "percentage": 8.51, "trend": -1 },
                        { "class": "Infernalist", "percentage": 5.41, "trend": -1 }
                    ]
                }
            ]
        }"#,
    )
    .unwrap();

    let meta = parse_build_index_state(&json, "Conquerors of Wraeclast").expect("matched league");
    assert_eq!(meta.total_characters, 124_030);
    assert!((meta.ascendancy_shares["master at arms"] - 23.14).abs() < 0.01);
    assert!((meta.ascendancy_shares["acolyte of chayula"] - 14.01).abs() < 0.01);
    assert!((meta.ascendancy_shares["infiltrator"] - 8.51).abs() < 0.01);

    assert!(parse_build_index_state(&json, "Unknown League").is_none());
}

#[test]
fn meta_weight_context_boosts_ladder_meta_and_empirical_price_lift_without_boosting_junk() {
    use poe2_price_core::{
        slot_mod_weight_scored, slot_mod_weight_with_meta, BuildMetaSnapshot, ClassTrend,
        MetaWeightContext,
    };

    let mut shares = std::collections::HashMap::new();
    shares.insert("master at arms".into(), 30.0);
    shares.insert("titan".into(), 18.0);
    shares.insert("acolyte of chayula".into(), 22.0);
    shares.insert("infiltrator".into(), 10.0);
    shares.insert("stormweaver".into(), 2.0);
    let build_meta = BuildMetaSnapshot {
        total_characters: 100_000,
        ascendancy_shares: shares,
    };

    let mut weights = std::collections::HashMap::new();
    weights.insert("explicit.stat_chaos_res".to_string(), 0.65);
    weights.insert("explicit.stat_thorns".to_string(), 0.90);

    // Low sample_count (< 25) must be ignored.
    let small_ct = ClassTrend {
        sample_count: 10,
        feature_weights: weights.clone(),
        ..Default::default()
    };
    let ctx_small = MetaWeightContext::from_sources(Some(&build_meta), Some(&small_ct));
    assert!(ctx_small.stat_price_lift.is_empty());

    // Sufficient sample_count (>= 25) applies empirical lift.
    let big_ct = ClassTrend {
        sample_count: 80,
        feature_weights: weights,
        ..Default::default()
    };
    let ctx = MetaWeightContext::from_sources(Some(&build_meta), Some(&big_ct));
    assert!(ctx.tag_bonuses["melee"] > 0.0);
    assert!(ctx.tag_bonuses["chaos"] > 0.0);
    assert!(ctx.tag_bonuses["caster"] < 0.0);

    let chaos_base = slot_mod_weight_scored(
        "Rings",
        "+25% to Chaos Resistance",
        "explicit.stat_chaos_res",
        25.0,
        None,
        None,
    );
    let chaos_meta = slot_mod_weight_with_meta(
        "Rings",
        "+25% to Chaos Resistance",
        "explicit.stat_chaos_res",
        25.0,
        None,
        None,
        Some(&ctx),
    );
    assert!(chaos_meta > chaos_base + 5.0, "chaos res should be boosted");

    // Junk mod (base <= 25.0) must NEVER be boosted into auto-selection.
    let thorns_base = slot_mod_weight_scored(
        "Body Armours",
        "139 to 214 Physical Thorns damage",
        "explicit.stat_thorns",
        176.0,
        None,
        None,
    );
    let thorns_meta = slot_mod_weight_with_meta(
        "Body Armours",
        "139 to 214 Physical Thorns damage",
        "explicit.stat_thorns",
        176.0,
        None,
        None,
        Some(&ctx),
    );
    assert!(thorns_base <= 25.0);
    assert_eq!(
        thorns_meta, thorns_base,
        "junk mod must never get meta boost"
    );
}

#[test]
fn build_query_with_meta_shifts_borderline_mod_selection_toward_live_meta() {
    use poe2_price_core::{build_query_with_meta, ClassTrend, MetaWeightContext};
    let db = StatDb::from_json_str(
        r##"{
            "result": [
                { "label": "Explicit", "entries": [
                    { "id": "explicit.stat_life", "text": "+# to maximum Life", "type": "explicit" },
                    { "id": "explicit.stat_fire_res", "text": "+#% to Fire Resistance", "type": "explicit" },
                    { "id": "explicit.stat_chaos_res", "text": "+#% to Chaos Resistance", "type": "explicit" },
                    { "id": "explicit.stat_rarity", "text": "#% increased Rarity of Items found", "type": "explicit" },
                    { "id": "explicit.stat_flat_cold", "text": "Adds # to # Cold damage to Attacks", "type": "explicit" },
                    { "id": "explicit.stat_flat_fire", "text": "Adds # to # Fire damage to Attacks", "type": "explicit" }
                ] },
                { "label": "Implicit", "entries": [
                    { "id": "implicit.stat_fire_res", "text": "+#% to Fire Resistance", "type": "implicit" }
                ] },
                { "label": "Pseudo", "entries": [
                    { "id": "pseudo.pseudo_total_elemental_resistance", "text": "+#% total Elemental Resistance", "type": "pseudo" },
                    { "id": "pseudo.pseudo_total_chaos_resistance", "text": "+#% total to Chaos Resistance", "type": "pseudo" }
                ] }
            ]
        }"##,
    )
    .unwrap();

    // Implicit +25% Fire Res + explicit +38% Fire Res => pseudo +63% Ele Res (base 88).
    // Flat Cold avg 15 => base 84 + T2 8 = 92 (enabled with None meta), downgraded -8 => 84 < 88 with meta.
    let ring = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nMeta Band\nRuby Ring\n--------\nItem Level: 79\n--------\n{ Implicit Modifier — Elemental, Fire, Resistance }\n+25% to Fire Resistance (implicit)\n--------\n{ Prefix Modifier \"Vigorous\" (Tier: 2) }\n+110 to maximum Life\n{ Prefix Modifier \"Glacial\" (Tier: 2) }\nAdds 12 to 18 Cold damage to Attacks\n{ Prefix Modifier \"Incinerating\" (Tier: 2) }\nAdds 15 to 25 Fire damage to Attacks\n{ Suffix Modifier \"of the Phoenix\" (Tier: 2) }\n+38% to Fire Resistance\n{ Suffix Modifier \"of Banishing\" (Tier: 2) }\n+26% to Chaos Resistance\n{ Suffix Modifier \"of Excavation\" (Tier: 2) }\n+18% increased Rarity of Items found\n",
    )
    .unwrap();

    let (_qb, base_rows) = build_query_with_meta(
        &ring,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
        None,
    );
    assert!(
        base_rows
            .iter()
            .find(|r| r.stat_id == "explicit.stat_flat_cold")
            .map(|r| r.enabled)
            .unwrap_or(false),
        "without meta penalty, Cold damage (92.0) should stay enabled"
    );

    let mut fw = std::collections::HashMap::new();
    fw.insert("explicit.stat_rarity".to_string(), 0.9);
    fw.insert("explicit.stat_flat_cold".to_string(), -0.6);
    let ct = ClassTrend {
        sample_count: 100,
        feature_weights: fw,
        ..Default::default()
    };
    let meta = MetaWeightContext::from_sources(None, Some(&ct));

    let (_q, rows) = build_query_with_meta(
        &ring,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
        Some(&meta),
    );
    let rarity_on = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_rarity")
        .map(|r| r.enabled)
        .unwrap_or(false);
    let cold_on = rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_flat_cold")
        .map(|r| r.enabled)
        .unwrap_or(false);
    assert!(rarity_on, "empirically boosted Rarity should be enabled");
    assert!(
        !cold_on,
        "empirically downgraded Cold damage should lose the borderline slot"
    );
}

#[test]
fn weapon_dps_filter_uses_q20_is_editable_and_exempts_caster_wands() {
    use poe2_price_core::{listing_matches_filter, ItemSummary, Listing};
    let db = StatDb::from_json_str(
        r##"{
            "result": [
                { "label": "Explicit", "entries": [
                    { "id": "explicit.stat_phys_pct", "text": "#% increased Physical Damage", "type": "explicit" },
                    { "id": "explicit.stat_skills", "text": "+# to Level of all Melee Skills", "type": "explicit" }
                ] }
            ]
        }"##,
    )
    .unwrap();
    let cfg = SearchConfig::default();

    // 1. 0%-quality uncorrupted Rare Two Hand Sword: raw pDPS = 375, Q20 pDPS = 450.
    let sword = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nAsh Blade\nGreatsword\n--------\nPhysical Damage: 200-400\nCritical Hit Chance: 7.50%\nAttacks per Second: 1.25\n--------\nItem Level: 80\n--------\n{ Prefix Modifier \"Bloodthirsty\" (Tier: 3) }\n110% increased Physical Damage\n{ Suffix Modifier \"of Conflict\" (Tier: 3) }\n+3 to Level of all Melee Skills\n",
    )
    .unwrap();
    let (std_q, std_rows) = build_query(&sword, &db, SearchMode::Standard, &cfg, None);
    let dps_row = std_rows
        .iter()
        .find(|r| r.stat_id == "__pdps")
        .expect("standard should expose __pdps row");
    assert_eq!(dps_row.kind, "equip");
    assert_eq!(dps_row.label, "Physical DPS (Q20)");
    assert_eq!(dps_row.value, 450.0);
    assert_eq!(dps_row.min, Some(380.0));
    assert_eq!(dps_row.max, Some(590.0));
    assert_eq!(
        std_q["query"]["filters"]["equipment_filters"]["filters"]["pdps"]["min"].as_f64(),
        Some(380.0)
    );
    assert_eq!(
        std_q["query"]["filters"]["equipment_filters"]["filters"]["pdps"]["max"].as_f64(),
        Some(590.0)
    );
    // Must NOT leak "__pdps" into query.stats.
    let stats_str = std_q
        .pointer("/query/stats")
        .map(|v| v.to_string())
        .unwrap_or_default();
    assert!(!stats_str.contains("__pdps"));

    // Unticking __pdps removes equipment_filters.filters.pdps.
    let mut unchecked = std_rows.clone();
    unchecked
        .iter_mut()
        .find(|r| r.stat_id == "__pdps")
        .unwrap()
        .enabled = false;
    let (q_off, _) = build_query(&sword, &db, SearchMode::Standard, &cfg, Some(unchecked));
    assert!(q_off
        .pointer("/query/filters/equipment_filters/filters/pdps")
        .is_none());

    // Editing min updates query JSON and filters cached listings locally.
    let mut edited = std_rows.clone();
    let e_row = edited.iter_mut().find(|r| r.stat_id == "__pdps").unwrap();
    e_row.min = Some(420.0);
    let e_clone = e_row.clone();
    let (q_ed, _) = build_query(&sword, &db, SearchMode::Standard, &cfg, Some(edited));
    assert_eq!(
        q_ed["query"]["filters"]["equipment_filters"]["filters"]["pdps"]["min"].as_f64(),
        Some(420.0)
    );
    let mk_listing = |pdps: f64| Listing {
        listing_id: "l".into(),
        price_amount: 10.0,
        currency: "exalted".into(),
        price_ex: Some(10.0),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(10.0),
        indexed: None,
        account: "a".into(),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: "s".into(),
            type_line: "Greatsword".into(),
            ilvl: Some(80),
            mods: vec![],
            corrupted: false,
            rarity: Rarity::Rare,
            dps: Some(pdps),
            pdps: Some(pdps),
            edps: None,
            ar: None,
            ev: None,
            es: None,
            spirit: None,
            icon: None,
            quality: Some(20),
            sockets: 0,
            socketed_items: vec![],
            implicit_mods: vec![],
            rune_mods: vec![],
            fractured_mods: vec![],
            enchant_mods: vec![],
            explicit_mods: vec![],
            fractured_tiers: vec![],
            explicit_tiers: vec![],
        },
        stat_ids: vec![],
        stat_values: vec![("__pdps".into(), pdps)],
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_score: 1.0,
        diff_summary: None,
    };
    assert!(listing_matches_filter(&mk_listing(450.0), &e_clone));
    assert!(!listing_matches_filter(&mk_listing(390.0), &e_clone));

    // Broad mode also includes Q20 pDPS (70% -> 310, max=None) and skips local phys %.
    let (_bq, brd_rows) = build_query(&sword, &db, SearchMode::Broad, &cfg, None);
    let b_dps = brd_rows
        .iter()
        .find(|r| r.stat_id == "__pdps")
        .expect("broad __pdps");
    assert_eq!(b_dps.min, Some(310.0));
    assert_eq!(b_dps.max, None);
    let b_phys = brd_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_phys_pct")
        .expect("broad local phys row");
    assert!(
        !b_phys.enabled,
        "broad mode should not double-filter local phys %"
    );

    // 2. Corrupted 0%-quality Sword preserves raw pDPS = 375.
    let corr = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nAsh Blade\nGreatsword\n--------\nPhysical Damage: 200-400\nCritical Hit Chance: 7.50%\nAttacks per Second: 1.25\n--------\nItem Level: 80\n--------\n{ Prefix Modifier \"Bloodthirsty\" (Tier: 3) }\n110% increased Physical Damage\n--------\nCorrupted\n",
    )
    .unwrap();
    let (_cq, c_rows) = build_query(&corr, &db, SearchMode::Standard, &cfg, None);
    let c_dps = c_rows
        .iter()
        .find(|r| r.stat_id == "__pdps")
        .expect("corrupted __pdps");
    assert_eq!(c_dps.label, "Physical DPS");
    assert_eq!(c_dps.value, 375.0);

    // 3. Pure Caster Wand emits NO equip DPS row or equipment_filters DPS filter.
    let wand = parse_item_text(
        "Item Class: Wands\nRarity: Rare\nSpell Twig\nAttuned Wand\n--------\nPhysical Damage: 12-22\nLightning Damage: 10-30\nCritical Hit Chance: 7.00%\nAttacks per Second: 1.40\n--------\nItem Level: 80\n",
    )
    .unwrap();
    let (wq, w_rows) = build_query(&wand, &db, SearchMode::Standard, &cfg, None);
    assert!(!w_rows.iter().any(|r| r.kind == "equip"));
    assert!(wq
        .pointer("/query/filters/equipment_filters/filters/pdps")
        .is_none());
    assert!(wq
        .pointer("/query/filters/equipment_filters/filters/dps")
        .is_none());
}

#[test]
fn magic_flasks_use_exact_base_flask_category_and_decimal_breakpoints() {
    let db = StatDb::from_json_str(
        r##"{
            "result": [
                { "label": "Explicit", "entries": [
                    { "id": "explicit.stat_700317374", "text": "#% increased Amount Recovered", "type": "explicit" },
                    { "id": "explicit.stat_1873752457", "text": "Gains # Charges per Second", "type": "explicit" },
                    { "id": "explicit.stat_2503377690", "text": "#% of Recovery applied Instantly", "type": "explicit" }
                ] }
            ]
        }"##,
    )
    .unwrap();
    let bases = vec![
        "Ultimate Life Flask".to_string(),
        "Ultimate Mana Flask".to_string(),
    ];
    let cfg = SearchConfig::default();

    let life_raw = "Item Class: Life Flasks\nRarity: Magic\nFull-bodied Ultimate Life Flask of the Sylvan\n--------\nRecovers 1398 (augmented) Life over 3 Seconds\nConsumes 10 of 75 Charges on use\nCurrently has 0 Charges\n--------\nRequires: Level 60\n--------\nItem Level: 79\n--------\n{ Prefix Modifier \"Full-bodied\" (Tier: 6) }\n52(51-55)% increased Amount Recovered\n{ Suffix Modifier \"of the Sylvan\" (Tier: 1) }\nGains 0.25 Charges per Second\n--------\nRight click to drink. Can only hold charges while in belt. Refill at Wells or by killing monsters.\n";
    let life_item = parse_item_text_with_bases(life_raw, &bases).unwrap();
    assert_eq!(life_item.base_type, "Ultimate Life Flask");
    assert!(
        !life_item
            .mods
            .iter()
            .any(|m| m.text.contains("Currently has")),
        "Currently has 0 Charges must not parse as a mod"
    );
    let (lq, l_rows) = build_query(&life_item, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(lq["query"]["type"], "Ultimate Life Flask");
    assert_eq!(
        lq["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"],
        "magic"
    );
    let chg = l_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_1873752457")
        .expect("charges/sec row");
    assert!(chg.enabled, "T1 charges/sec must stay enabled");
    let cmin = chg.min.expect("charges/sec min");
    assert!(
        (0.20..=0.25).contains(&cmin),
        "expected decimal min in 0.20..=0.25, got {}",
        cmin
    );
    let (lbq, _) = build_query(&life_item, &db, SearchMode::Broad, &cfg, None);
    assert_eq!(
        lbq["query"]["filters"]["type_filters"]["filters"]["category"]["option"],
        "flask.life"
    );

    let mana_raw = "Item Class: Mana Flasks\nRarity: Magic\nBubbling Ultimate Mana Flask of the Foliage\n--------\nRecovers 310 Mana over 3 Seconds\nConsumes 10 of 75 Charges on use\nCurrently has 0 Charges\n--------\nRequires: Level 60\n--------\nItem Level: 79\n--------\n{ Prefix Modifier \"Bubbling\" (Tier: 1) }\n29(28-30)% of Recovery applied Instantly\n{ Suffix Modifier \"of the Foliage\" (Tier: 3) }\nGains 0.15 Charges per Second\n--------\nRight click to drink. Can only hold charges while in belt. Refill at Wells or by killing monsters.\n";
    let mana_item = parse_item_text_with_bases(mana_raw, &bases).unwrap();
    assert_eq!(mana_item.base_type, "Ultimate Mana Flask");
    let (mq, m_rows) = build_query(&mana_item, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(mq["query"]["type"], "Ultimate Mana Flask");
    assert_eq!(
        mq["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"],
        "magic"
    );
    let inst = m_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_2503377690")
        .expect("instant recovery row");
    assert!(inst.enabled, "T1 instant recovery must be enabled");
    let mchg = m_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_1873752457")
        .expect("mana charges/sec row");
    let mmin = mchg.min.expect("mana charges/sec min");
    let mmax = mchg.max.expect("mana charges/sec max");
    assert!(
        (0.11..=0.15).contains(&mmin),
        "expected decimal min in 0.11..=0.15, got {}",
        mmin
    );
    assert!(
        (0.15..=0.25).contains(&mmax),
        "expected decimal max in 0.15..=0.25, got {}",
        mmax
    );
    let (mbq, _) = build_query(&mana_item, &db, SearchMode::Broad, &cfg, None);
    assert_eq!(
        mbq["query"]["filters"]["type_filters"]["filters"]["category"]["option"],
        "flask.mana"
    );
}

#[test]
fn unidentified_tier5_and_exceptional_normal_bases_build_valid_queries() {
    let db = StatDb::from_json_str(r#"{"result":[]}"#).unwrap();
    let cfg = SearchConfig::default();

    let unid_raw = "Item Class: Body Armours\nRarity: Rare\nExceptional Warlord Cuirass\n--------\nItem Level: 81\n--------\nUnidentified (Tier 5)\n";
    let unid = parse_item_text(unid_raw).unwrap();
    assert_eq!(unid.base_type, "Warlord Cuirass");
    assert!(unid.unidentified);
    assert_eq!(unid.unidentified_tier, Some(5));
    let (uq, _) = build_query(&unid, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(uq["query"]["type"], "Warlord Cuirass");
    assert_eq!(
        uq["query"]["filters"]["misc_filters"]["filters"]["identified"]["option"],
        "false"
    );
    assert_eq!(
        uq["query"]["filters"]["misc_filters"]["filters"]["unidentified_tier"]["min"],
        5
    );
    assert_eq!(
        uq["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"],
        81
    );

    let norm_raw = "Item Class: Belts\nRarity: Normal\nSuperior Heavy Belt\n--------\nQuality: +25% (augmented)\n--------\nItem Level: 78\n";
    let norm = parse_item_text(norm_raw).unwrap();
    assert_eq!(norm.base_type, "Heavy Belt");
    let (nq, _) = build_query(&norm, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(nq["query"]["type"], "Heavy Belt");
    assert!(nq
        .pointer("/query/filters/type_filters/filters/category")
        .is_none());
    assert_eq!(
        nq["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"],
        "normal"
    );
    assert_eq!(
        nq["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"],
        78
    );
    assert_eq!(
        nq["query"]["filters"]["type_filters"]["filters"]["quality"]["min"],
        25
    );
}

#[test]
fn standard_mode_requires_all_checked_mods_and_skips_redundant_hybrid_phys_weapon_mod() {
    let db = StatDb::from_json_str(
        r##"{
            "result": [
                { "id": "explicit", "entries": [
                    { "id": "explicit.stat_phys_pct", "text": "#% increased Physical Damage", "type": "explicit" },
                    { "id": "explicit.stat_acc", "text": "+# to Accuracy Rating", "type": "explicit" },
                    { "id": "explicit.stat_ele_atk", "text": "#% increased Elemental Damage with Attacks", "type": "explicit" },
                    { "id": "explicit.stat_flat_phys", "text": "Adds # to # Physical Damage", "type": "explicit" },
                    { "id": "explicit.stat_mana_kill", "text": "Gain # Mana per enemy killed", "type": "explicit" },
                    { "id": "explicit.stat_melee_lvl", "text": "+# to Level of all Melee Skills", "type": "explicit" },
                    { "id": "explicit.stat_as", "text": "#% increased Attack Speed (Local)", "type": "explicit" }
                ] },
                { "id": "implicit", "entries": [
                    { "id": "implicit.stat_range", "text": "#% increased Melee Strike Range with this weapon", "type": "implicit" }
                ] }
            ]
        }"##,
    )
    .unwrap();

    let raw = "Item Class: Two Hand Swords\nRarity: Rare\nFate Beak\nGreatsword\n--------\nQuality: +20% (augmented)\nPhysical Damage: 196-461 (augmented)\nCritical Hit Chance: 7.50%\nAttacks per Second: 1.10 (augmented)\n--------\nRequires: Level 73, 171 (augmented) Str, 62 (augmented) Dex\n--------\nSockets: S S \n--------\nItem Level: 81\n--------\n36% increased Physical Damage (rune)\n--------\n{ Implicit Modifier — Attack }\n25% increased Melee Strike Range with this weapon\n--------\n{ Fractured Prefix Modifier \"Conqueror's\" (Tier: 3) — Damage, Physical, Attack }\n61(55-64)% increased Physical Damage\n+126(124-149) to Accuracy Rating\n{ Prefix Modifier \"Devastating\" (Tier: 1) — Damage, Elemental, Fire, Cold, Lightning }\n129(120-139)% increased Elemental Damage with Attacks\n{ Desecrated Prefix Modifier \"Glinting\" (Tier: 9) — Damage, Physical, Attack }\nAdds 2(2-3) to 5(5-7) Physical Damage\n{ Fractured Suffix Modifier \"of Assimilation\" (Tier: 1) — Mana }\nGain 37(36-45) Mana per enemy killed\n{ Suffix Modifier \"of Conflict\" (Tier: 3) — Attack }\n+3 to Level of all Melee Skills\n{ Suffix Modifier \"of Ease\" (Tier: 7) — Attack, Speed }\n10(8-10)% increased Attack Speed\n--------\nFractured Item\n";
    let item = parse_item_text(raw).unwrap();
    let cfg = SearchConfig::default();

    let (std_q, std_rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(std_q["query"]["stats"][0]["type"], "and");

    let melee_row = std_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_melee_lvl")
        .expect("melee skills row");
    assert!(melee_row.enabled, "+3 Melee Skills must stay enabled");

    let ele_row = std_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_ele_atk")
        .expect("ele attack row");
    assert!(
        ele_row.enabled,
        "T1 Ele Damage with Attacks must stay enabled"
    );

    let phys_row = std_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_phys_pct")
        .expect("Conqueror's hybrid phys row");
    assert!(
        !phys_row.enabled,
        "redundant hybrid local phys/acc must not be re-enabled by its accuracy line"
    );

    let filters = std_q["query"]["stats"][0]["filters"].as_array().unwrap();
    let melee_f = filters
        .iter()
        .find(|f| f["id"] == "explicit.stat_melee_lvl")
        .expect("+3 Melee Skills must be required in Standard AND group");
    assert_eq!(melee_f["value"]["min"], 3.0);
    assert_eq!(melee_f["value"]["max"], 3.0);

    // Broad mode must ALSO keep +3 Melee Skills inside a mandatory "and" group.
    let (brd_q, _) = build_query(&item, &db, SearchMode::Broad, &cfg, None);
    assert_eq!(brd_q["query"]["stats"][0]["type"], "and");
    assert!(
        brd_q["query"]["stats"][0]["filters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["id"] == "explicit.stat_melee_lvl"),
        "Broad mode must keep +3 Melee Skills mandatory"
    );
}

#[test]
fn market_currency_formatter_converts_high_exalted_to_chaos_and_divine() {
    use poe2_price_core::{format_price_market, format_price_short_market, should_display_chaos};
    let div = Some(300.0);
    let chaos = Some(12.5);

    assert!(!should_display_chaos(15.0, div, chaos));
    assert_eq!(format_price_market(15.0, div, chaos), "15 ex (0.05 div)");
    assert_eq!(format_price_short_market(15.0, div, chaos), "15 ex");

    assert!(should_display_chaos(58.0, div, chaos));
    assert_eq!(format_price_market(58.0, div, chaos), "4.6 c (58 ex)");
    assert_eq!(format_price_short_market(58.0, div, chaos), "4.6 c");

    assert!(should_display_chaos(186.0, div, chaos));
    assert_eq!(format_price_market(186.0, div, chaos), "15 c (186 ex)");
    assert_eq!(format_price_short_market(186.0, div, chaos), "15 c");

    assert!(!should_display_chaos(360.0, div, chaos));
    assert_eq!(format_price_market(360.0, div, chaos), "1.2 div (360 ex)");
    assert_eq!(format_price_short_market(360.0, div, chaos), "1.2 div");

    // Without chaos rate, gracefully falls back to ex/div.
    assert!(!should_display_chaos(186.0, div, None));
    assert_eq!(format_price_market(186.0, div, None), "186 ex (0.62 div)");
}

#[test]
fn low_sample_size_caps_confidence_and_warns_not_definitive() {
    use poe2_price_core::{compute_recommendation, PriceThresholds};
    let now = Utc::now();
    let cfg_t = PriceThresholds::default();
    let mk = |i: usize, p: f64| ListingSample {
        price_ex: Some(p),
        indexed: Some(now),
        account: format!("acct_{}", i),
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_weight: 1.0,
    };

    let e0 = estimate(&[], now);
    assert_eq!(e0.confidence, Confidence::None);
    let r0 = compute_recommendation(&e0, SearchMode::Standard, &cfg_t, Some(300.0));
    assert!(r0.contains("Too few listings") && r0.contains("cannot price definitively"));

    let e1 = estimate(&[mk(0, 50.0)], now);
    assert_eq!(e1.confidence, Confidence::Low);
    assert!(e1.confidence_pct <= 25, "got {}", e1.confidence_pct);
    let r1 = compute_recommendation(&e1, SearchMode::Standard, &cfg_t, Some(300.0));
    assert!(r1.contains("Sample too low (1 listing)") && r1.contains("cannot price definitively"));

    let e2 = estimate(&[mk(0, 50.0), mk(1, 52.0)], now);
    assert_eq!(e2.confidence, Confidence::Low);
    assert!(e2.confidence_pct <= 38, "got {}", e2.confidence_pct);
    let r2 = compute_recommendation(&e2, SearchMode::Standard, &cfg_t, Some(300.0));
    assert!(r2.contains("Sample too low (2 listings)"));

    let e3 = estimate(&[mk(0, 50.0), mk(1, 51.0), mk(2, 52.0)], now);
    assert_ne!(e3.confidence, Confidence::High);
    assert!(e3.confidence_pct <= 62, "got {}", e3.confidence_pct);
}

#[test]
fn armour_q20_defense_filters_normalize_skip_local_and_filter_pool() {
    let db = load_stats_db();
    let cfg = SearchConfig::default();

    // 1. Uncorrupted 0%-quality ES chest -> Q20 = 600 -> min 510, max None, local ES skipped in Standard & Broad.
    let es_raw = "Item Class: Body Armours\nRarity: Rare\nAstral Robe\nVile Robe\n--------\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\n+80 to maximum Energy Shield\n+90 to maximum Life\n";
    let chest = parse_item_text(es_raw).expect("chest parse");
    let (std_q, std_rows) = build_query(&chest, &db, SearchMode::Standard, &cfg, None);
    let es_row = std_rows
        .iter()
        .find(|r| r.stat_id == "__es")
        .expect("standard __es");
    assert_eq!(es_row.kind, "equip");
    assert_eq!(es_row.value, 600.0);
    assert_eq!(es_row.min, Some(510.0));
    assert_eq!(es_row.max, None);
    assert_eq!(
        std_q["query"]["filters"]["equipment_filters"]["filters"]["es"]["min"],
        510.0
    );
    assert!(
        std_q["query"]["filters"]["equipment_filters"]["filters"]["es"]
            .get("max")
            .is_none()
    );
    let stats_str = std_q["query"]["stats"].to_string();
    assert!(
        !stats_str.contains("__es"),
        "__es must never leak into query.stats"
    );

    // Unticking __es removes equipment_filters.filters.es.
    let mut unchecked = std_rows.clone();
    unchecked
        .iter_mut()
        .find(|r| r.stat_id == "__es")
        .unwrap()
        .enabled = false;
    let (q_off, _) = build_query(&chest, &db, SearchMode::Standard, &cfg, Some(unchecked));
    assert!(q_off
        .pointer("/query/filters/equipment_filters/filters/es")
        .is_none());

    // Broad mode also emits __es and skips local ES.
    let (_brd_q, brd_rows) = build_query(&chest, &db, SearchMode::Broad, &cfg, None);
    assert!(brd_rows.iter().any(|r| r.stat_id == "__es" && r.enabled));
    let brd_local_es = brd_rows
        .iter()
        .find(|r| r.stat_id == "explicit.stat_4052037485")
        .expect("broad local es row");
    assert!(!brd_local_es.enabled);

    // 2. Corrupted 0%-quality ES chest stays raw (500 * 0.85 = 425 -> 420 breakpoint).
    let corr_raw = "Item Class: Body Armours\nRarity: Rare\nAstral Robe\nVile Robe\n--------\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\n+80 to maximum Energy Shield\n--------\nCorrupted\n";
    let corr = parse_item_text(corr_raw).expect("corrupted chest");
    let (corr_q, corr_rows) = build_query(&corr, &db, SearchMode::Standard, &cfg, None);
    let corr_es = corr_rows
        .iter()
        .find(|r| r.stat_id == "__es")
        .expect("corrupted __es");
    assert_eq!(corr_es.value, 500.0);
    assert_eq!(corr_es.min, Some(420.0));
    assert_eq!(
        corr_q["query"]["filters"]["equipment_filters"]["filters"]["es"]["min"],
        420.0
    );

    // 3. Hybrid AR/ES chest emits both __ar and __es and skips local hybrid % increased AR/ES.
    let hyb_raw = "Item Class: Body Armours\nRarity: Rare\nIron Mantle\nSacred Mantle\n--------\nQuality: +20%\nArmour: 400\nEnergy Shield: 200\n--------\nItem Level: 80\n--------\n90% increased Armour and Energy Shield\n+90 to maximum Life\n";
    let hyb = parse_item_text(hyb_raw).expect("hybrid chest");
    let (_hyb_q, hyb_rows) = build_query(&hyb, &db, SearchMode::Standard, &cfg, None);
    assert!(hyb_rows.iter().any(|r| r.stat_id == "__ar" && r.enabled));
    assert!(hyb_rows.iter().any(|r| r.stat_id == "__es" && r.enabled));
    if let Some(hyb_mod) = hyb_rows.iter().find(|r| {
        r.label
            .to_ascii_lowercase()
            .contains("increased armour and energy shield")
    }) {
        assert!(!hyb_mod.enabled, "local hybrid AR/ES mod should be skipped");
    }

    // 4. Local pool filter filters cached listings on __es / __ar in 0ms.
    let mk_arm = |id: &str, ar: f64, es: f64| Listing {
        listing_id: id.into(),
        price_amount: 50.0,
        currency: "exalted".into(),
        price_ex: Some(50.0),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(50.0),
        indexed: Some(Utc::now()),
        account: format!("acct_{}", id),
        seller_status: SellerStatus::Online,
        item_summary: ItemSummary {
            name: id.into(),
            type_line: "Vile Robe".into(),
            ilvl: Some(82),
            mods: vec![],
            corrupted: false,
            rarity: Rarity::Rare,
            dps: None,
            pdps: None,
            edps: None,
            ar: Some(ar),
            ev: None,
            es: Some(es),
            spirit: None,
            icon: None,
            quality: Some(20),
            sockets: 0,
            socketed_items: vec![],
            implicit_mods: vec![],
            rune_mods: vec![],
            fractured_mods: vec![],
            enchant_mods: vec![],
            explicit_mods: vec![],
            fractured_tiers: vec![],
            explicit_tiers: vec![],
        },
        stat_ids: vec![],
        stat_values: vec![
            ("__ar".into(), ar),
            ("__es".into(), es),
            ("explicit.stat_3299347043".into(), 95.0),
        ],
        buyout_kind: BuyoutKind::InstantBuyout,
        similarity_score: 1.0,
        diff_summary: None,
    };
    let pool = vec![mk_arm("hi", 500.0, 560.0), mk_arm("lo", 200.0, 300.0)];
    let filtered = filter_listing_pool(&pool, &std_rows, true);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].listing_id, "hi");

    // 5. CraftingBase armour emits NO __ar/__ev/__es equip filter.
    let cb_raw = "Item Class: Body Armours\nRarity: Normal\nVile Robe\n--------\nEnergy Shield: 300\n--------\nItem Level: 82\n";
    let cb = parse_item_text(cb_raw).expect("crafting base chest");
    let (_cb_q, cb_rows) = build_query(&cb, &db, SearchMode::Standard, &cfg, None);
    assert!(!cb_rows.iter().any(|r| r.kind == "equip"));
}

#[test]
fn thin_market_fallback_drops_non_discrete_max_and_widens_securable() {
    let mk_row = |id: &str, label: &str, min: f64, max: Option<f64>| FilterRow {
        stat_id: id.into(),
        label: label.into(),
        value: min,
        min: Some(min),
        max,
        option: None,
        enabled: true,
        kind: "explicit".into(),
        affix_tag: None,
        extra_stats: vec![],
        mod_name: None,
        inverted: false,
        roll_bounds: None,
        alt_ids: vec![],
    };
    let rows = vec![
        mk_row("explicit.life", "+100 to maximum Life", 90.0, Some(115.0)),
        mk_row(
            "explicit.skills",
            "+3 to Level of all Melee Skills",
            3.0,
            Some(3.0),
        ),
    ];
    let cfg = SearchConfig::default(); // listing_status = "securable"

    let (fb_rows, fb_cfg, label, widened) =
        PriceEngine::build_thin_market_fallback(&rows, &cfg).expect("should build fallback");
    assert_eq!(label, "Max relaxed + offline");
    assert!(widened);
    assert_eq!(fb_cfg.listing_status, "any");
    assert_eq!(fb_rows[0].max, None, "non-discrete max should be dropped");
    assert_eq!(
        fb_rows[1].max,
        Some(3.0),
        "discrete +3 Melee Skills max stays pinned"
    );

    // Already "any" with no non-discrete max caps -> None.
    assert!(PriceEngine::build_thin_market_fallback(&fb_rows, &fb_cfg).is_none());

    // Already "any" but still has non-discrete max -> "Max caps relaxed", widened = false.
    let cfg_any = SearchConfig {
        listing_status: "any".into(),
        ..SearchConfig::default()
    };
    let (_fb2, _c2, lbl2, wid2) =
        PriceEngine::build_thin_market_fallback(&rows, &cfg_any).expect("max-only fallback");
    assert_eq!(lbl2, "Max caps relaxed");
    assert!(!wid2);
}

#[test]
fn floor_subset_builder_drops_weakest_first_and_handles_single_mod_plus_equip() {
    let chest = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nDoom Shroud\nVile Robe\n--------\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\n+90 to maximum Life\n+40% to Fire Resistance\n+30 to Spirit\n",
    )
    .expect("chest");
    let mk_row = |id: &str, label: &str, kind: &str, min: f64, max: Option<f64>| FilterRow {
        stat_id: id.into(),
        label: label.into(),
        value: min,
        min: Some(min),
        max,
        option: None,
        enabled: true,
        kind: kind.into(),
        affix_tag: None,
        extra_stats: vec![],
        mod_name: None,
        inverted: false,
        roll_bounds: None,
        alt_ids: vec![],
    };

    // Case A: only secondary rolls can be dropped, with the Spirit and equip gates retained.
    let rows3 = vec![
        mk_row("__es", "Energy Shield (Q20)", "equip", 510.0, None),
        mk_row(
            "explicit.life",
            "+90 to maximum Life",
            "explicit",
            80.0,
            Some(100.0),
        ),
        mk_row(
            "explicit.res",
            "+40% to Fire Resistance",
            "explicit",
            35.0,
            Some(45.0),
        ),
        mk_row(
            "explicit.spirit",
            "+30 to Spirit",
            "explicit",
            25.0,
            Some(35.0),
        ),
    ];
    let cands3 = PriceEngine::build_floor_subsets(&chest, &rows3);
    assert_eq!(cands3.len(), 2);
    for c in &cands3 {
        let eq = c.filters.iter().find(|r| r.stat_id == "__es").unwrap();
        assert!(eq.enabled, "equip filter stays enabled");
        assert!(
            c.filters
                .iter()
                .filter(|r| r.enabled && r.stat_id != "explicit.spirit")
                .all(|r| r.max.is_none()),
            "floor subsets drop secondary max caps"
        );
        let spirit = c
            .filters
            .iter()
            .find(|row| row.stat_id == "explicit.spirit")
            .unwrap();
        assert!(spirit.enabled);
        assert_eq!((spirit.min, spirit.max), (Some(25.0), Some(35.0)));
    }

    // Case B: 1 enabled mod + 1 enabled equip -> 2 subsets (chassis-only + mod-only).
    let rows1 = vec![
        mk_row("__es", "Energy Shield (Q20)", "equip", 510.0, None),
        mk_row(
            "explicit.life",
            "+90 to maximum Life",
            "explicit",
            80.0,
            Some(100.0),
        ),
    ];
    let cands1 = PriceEngine::build_floor_subsets(&chest, &rows1);
    assert_eq!(cands1.len(), 2);
    assert!(cands1[0]
        .filters
        .iter()
        .any(|r| r.stat_id == "__es" && r.enabled));
    assert!(!cands1[0]
        .filters
        .iter()
        .any(|r| r.stat_id == "explicit.life" && r.enabled));
    assert!(!cands1[1]
        .filters
        .iter()
        .any(|r| r.stat_id == "__es" && r.enabled));
    assert!(cands1[1]
        .filters
        .iter()
        .any(|r| r.stat_id == "explicit.life" && r.enabled));

    // Case C: 0 enabled mods -> empty.
    assert!(PriceEngine::build_floor_subsets(&chest, &[]).is_empty());
}

#[test]
fn dual_preset_switches_between_wearable_and_base_item_queries() {
    let db = load_stats_db();
    let chest = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nDoom Shroud\nVile Robe\n--------\nQuality: +20%\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\n+90 to maximum Life\n+40% to Fire Resistance\n",
    )
    .expect("ilvl 82 chest");
    assert!(
        has_dual_preset(&chest),
        "ilvl 82 rare should offer dual preset"
    );

    let base_cfg = SearchConfig {
        force_base_preset: Some(true),
        ..SearchConfig::default()
    };
    let (base_q, base_rows) = build_query(&chest, &db, SearchMode::Standard, &base_cfg, None);
    assert_eq!(base_q["query"]["type"], "Vile Robe");
    assert_eq!(
        base_q["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"],
        82
    );
    assert!(
        !base_rows.iter().any(|r| r.kind == "equip"),
        "base preset omits equip def filter"
    );

    let wear_cfg = SearchConfig {
        force_base_preset: Some(false),
        ..SearchConfig::default()
    };
    let (wear_q, wear_rows) = build_query(&chest, &db, SearchMode::Standard, &wear_cfg, None);
    assert!(
        wear_q["query"]["filters"]["equipment_filters"]["filters"]["es"]["min"]
            .as_f64()
            .is_some()
    );
    assert!(wear_rows.iter().any(|r| r.stat_id == "__es" && r.enabled));

    let corr = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nDoom Shroud\nVile Robe\n--------\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\nCorrupted\n",
    )
    .expect("corrupted");
    assert!(!has_dual_preset(&corr));

    let flask = parse_item_text(
        "Item Class: Life Flasks\nRarity: Rare\nUltimate Life Flask\n--------\nItem Level: 82\n",
    )
    .expect("flask");
    assert!(!has_dual_preset(&flask));
}

#[test]
fn parse_listing_extracts_seller_online_afk_offline_and_distinct_seller_count() {
    use poe2_price_core::parse_listing_json;
    let ninja = NinjaPrices::default();
    let mk_json = |id: &str, acct: &str, online_json: &str| -> serde_json::Value {
        serde_json::from_str(&format!(
            r#"{{
                "id": "{id}",
                "listing": {{
                    "price": {{ "type": "~price", "amount": 10, "currency": "exalted" }},
                    "fee": 100,
                    "account": {{ "name": "{acct}" {online_json} }}
                }},
                "item": {{ "name": "Test", "typeLine": "Ruby Ring", "ilvl": 80, "rarity": "Rare" }}
            }}"#
        ))
        .unwrap()
    };

    let l_on = parse_listing_json(&mk_json("1", "alice", r#","online": {}"#), &ninja).unwrap();
    assert_eq!(l_on.seller_status, SellerStatus::Online);
    let l_afk = parse_listing_json(
        &mk_json("2", "bob", r#","online": {"status":"afk"}"#),
        &ninja,
    )
    .unwrap();
    assert_eq!(l_afk.seller_status, SellerStatus::Afk);
    let l_off = parse_listing_json(&mk_json("3", "carol", ""), &ninja).unwrap();
    assert_eq!(l_off.seller_status, SellerStatus::Offline);
    let l_null = parse_listing_json(&mk_json("4", "dave", r#","online": null"#), &ninja).unwrap();
    assert_eq!(l_null.seller_status, SellerStatus::Offline);

    // Spammer with 6 listings counts as 1 distinct seller.
    let mut spam = Vec::new();
    for i in 0..6 {
        let mut l = l_on.clone();
        l.listing_id = format!("spam_{}", i);
        l.account = "Spammer".into();
        spam.push(l);
    }
    spam.push(l_afk);
    assert_eq!(count_distinct_priced_sellers(&spam), 2);
}

#[test]
fn ml_model_explains_top_price_drivers() {
    use poe2_price_core::{LocalMlModel, Observation, SlotGroup, FEATURE_DIM};
    let now = Utc::now();
    let mut obs = Vec::new();
    for i in 0..40 {
        let high = i >= 20;
        let pdps = if high {
            520.0 + (i % 5) as f64 * 10.0
        } else {
            140.0 + (i % 5) as f64 * 10.0
        };
        let price = if high {
            300.0 + (i % 5) as f64 * 15.0
        } else {
            8.0 + (i % 5) as f64 * 2.0
        };
        obs.push(Observation {
            listing_key: None,
            seller_key: None,
            league: "Standard".into(),
            item_class: "Two Hand Swords".into(),
            base_type: "Greatsword".into(),
            rarity: Rarity::Rare,
            ilvl: Some(80),
            stats: vec![("__pdps".into(), pdps), ("__ilvl".into(), 80.0)],
            price_ex: price,
            indexed: Some(now),
            fetched_at: now,
            corrupted: false,
            name: None,
        });
    }
    let model = LocalMlModel::train(&obs, &[]);
    let mut feat = [0.0; FEATURE_DIM];
    feat[0] = 80.0;
    feat[5] = 540.0;
    let drivers = model.explain("Standard", SlotGroup::Weapon, &feat);
    assert!(!drivers.is_empty(), "expected non-empty ML drivers");
    assert_eq!(drivers[0].0, "Q20 pDPS");
    assert!(
        drivers[0].1 > 0.0,
        "high pDPS should be positive lift: {:?}",
        drivers
    );
}

#[test]
fn normalizer_strips_iron_rune_per_defence_on_hybrid_armour() {
    use poe2_price_core::normalize_user_item;
    let raw = "Item Class: Body Armours\nRarity: Rare\nIron Shroud\nSacred Mantle\n--------\nQuality: +20%\nArmour: 400\nEvasion Rating: 300\n--------\nItem Level: 80\n--------\n20% increased Armour, Evasion and Energy Shield (rune)\n--------\n80% increased Armour\n20% increased Evasion Rating\n";
    let item = parse_item_text(raw).expect("hybrid armour parse");
    let norm = normalize_user_item(&item, &NinjaPrices::default());
    // Armour: 400 * (1.80 / 2.00) = 360.0 (uses only AR% = 80%, NOT AR%+EV% = 100%).
    let ar = norm.q20_ar.expect("q20_ar");
    // Evasion: 300 * (1.20 / 1.40) = 257.14 (uses only EV% = 20%).
    let ev = norm.q20_ev.expect("q20_ev");
    assert!((ar - 360.0).abs() < 0.5, "expected ~360 AR, got {}", ar);
    assert!((ev - 257.14).abs() < 0.5, "expected ~257.14 EV, got {}", ev);
}

#[test]
fn stats_combinatorial_placeholder_and_unscalable_and_polarity_invert() {
    let raw_stats = r##"{
        "result": [
            {
                "id": "explicit",
                "entries": [
                    { "id": "explicit.rage_hit", "text": "Gain # Rage on Melee Hit", "type": "explicit" },
                    { "id": "explicit.every_sec", "text": "Every 4 seconds, gain # Energy Shield", "type": "explicit" },
                    { "id": "explicit.inc_cost", "text": "#% increased Mana Cost of Skills", "type": "explicit" }
                ]
            }
        ]
    }"##;
    let db = StatDb::from_json_str(raw_stats).expect("stats db");
    let item = parse_item_text(
        "Item Class: Helmets\nRarity: Rare\nTest Helm\nIron Crown\n--------\nItem Level: 75\n--------\nEvery 4 seconds, gain 120 Energy Shield (unscalable value)\n(Reminder text ignored)\n25% reduced Mana Cost of Skills\n",
    )
    .expect("parse item");
    assert_eq!(item.mods.len(), 2, "reminder line should be stripped");
    let m0 = db
        .match_mod(&item.mods[0], &item.item_class)
        .expect("combinatorial match");
    assert_eq!(m0.id, "explicit.every_sec");
    assert_eq!(m0.values, vec![120.0]);
    assert!(!m0.inverted);
    let m1 = db
        .match_mod(&item.mods[1], &item.item_class)
        .expect("polarity swap match");
    assert_eq!(m1.id, "explicit.inc_cost");
    assert!(m1.inverted);
    assert_eq!(m1.values, vec![-25.0]);
}

#[test]
fn query_omits_collapse_on_securable_caps_offline_indexed_and_wires_pseudo_life_and_unique_roll_delta(
) {
    let db = load_stats_db();
    let cfg = SearchConfig::default();

    // 1. Default securable rare omits collapse: true.
    let ring = parse_item_text(
        "Item Class: Rings\nRarity: Rare\nSoul Band\nRuby Ring\n--------\nItem Level: 78\n--------\n+70 to maximum Life\n+30 to Strength\n+35% to Fire Resistance\n",
    )
    .expect("ring");
    let (rq, _rows) = build_query(&ring, &db, SearchMode::Standard, &cfg, None);
    assert!(
        rq.pointer("/query/filters/trade_filters/filters/collapse")
            .is_none(),
        "securable gear should omit server-side collapse"
    );

    // Non-securable ("any") keeps collapse: true, and thin fallback auto-sets indexed: 2weeks.
    let (_fb_f, fb_cfg, _lbl, widened) =
        PriceEngine::build_thin_market_fallback(&[], &cfg).expect("offline fallback");
    assert!(widened);
    assert_eq!(fb_cfg.indexed.as_deref(), Some("2weeks"));
    let (any_q, _) = build_query(&ring, &db, SearchMode::Standard, &fb_cfg, None);
    assert_eq!(
        any_q.pointer("/query/filters/trade_filters/filters/collapse/option"),
        Some(&serde_json::json!("true"))
    );
    assert_eq!(
        any_q.pointer("/query/filters/trade_filters/filters/indexed/option"),
        Some(&serde_json::json!("2weeks"))
    );

    // 2. Unique with <= 3 variable mods auto-enables in Standard & locks perfect roll.
    let uniq = parse_item_text(
        "Item Class: Boots\nRarity: Unique\nWanderlust\nWrapped Sandals\n--------\nItem Level: 40\n--------\n20(15-20)% increased Movement Speed\n",
    )
    .expect("unique");
    let (_uq, urows) = build_query(&uniq, &db, SearchMode::Standard, &cfg, None);
    let ms = urows
        .iter()
        .find(|r| r.label.contains("Movement Speed"))
        .expect("unique ms row");
    assert!(
        ms.enabled,
        "perfect roll on <=3-mod unique should auto-enable in Standard"
    );
    assert_eq!(ms.min, Some(20.0));
    assert_eq!(ms.max, Some(20.0));
    assert_eq!(ms.roll_bounds, Some((15.0, 20.0)));
}

#[test]
fn parser_extracts_area_level_waystone_props_and_gem_filters() {
    let db = load_stats_db();
    let cfg = SearchConfig::default();

    let ws = parse_item_text(
        "Item Class: Waystones\nRarity: Rare\nDeadly Waystone\nWaystone (Tier 15)\n--------\nWaystone Tier: 15\nItem Rarity: +80% (augmented)\nMonster Pack Size: +40% (augmented)\nArea Level: 79\n--------\nItem Level: 80\n",
    )
    .expect("waystone");
    assert_eq!(ws.map_tier, Some(15));
    assert_eq!(ws.map_iir, Some(80));
    assert_eq!(ws.map_packsize, Some(40));
    assert_eq!(ws.area_level, Some(79));
    let (wq, _) = build_query(&ws, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(
        wq.pointer("/query/filters/map_filters/filters/map_iir/min"),
        Some(&serde_json::json!(68))
    );
    assert_eq!(
        wq.pointer("/query/filters/map_filters/filters/map_packsize/min"),
        Some(&serde_json::json!(34))
    );
    assert_eq!(
        wq.pointer("/query/filters/misc_filters/filters/area_level/min"),
        Some(&serde_json::json!(79))
    );

    let gem = parse_item_text(
        "Item Class: Skill Gems\nRarity: Gem\nLightning Arrow\n--------\nLevel: 20\nQuality: +20%\nSockets: S S S S\n--------\nCorrupted\n",
    )
    .expect("gem");
    let (gq, _) = build_query(&gem, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(
        gq.pointer("/query/filters/misc_filters/filters/gem_level/min"),
        Some(&serde_json::json!(20))
    );
    assert_eq!(
        gq.pointer("/query/filters/type_filters/filters/quality/min"),
        Some(&serde_json::json!(20))
    );
    assert_eq!(
        gq.pointer("/query/filters/misc_filters/filters/gem_sockets/min"),
        Some(&serde_json::json!(4))
    );
    assert_eq!(
        gq.pointer("/query/filters/misc_filters/filters/corrupted/option"),
        Some(&serde_json::json!("true"))
    );
}

#[test]
fn ee2_parser_fixes_commas_cannot_use_unscalable_enhancement_flavour_and_status() {
    // 1. Comma-formatted weapon damage `414-1,043` parses accurately.
    let bow = parse_item_text(
        "Item Class: Bows\nRarity: Rare\nStorm Reach\nGemini Bow\n--------\nPhysical Damage: 414-1,043 (augmented)\nAttacks per Second: 1.25\n--------\nItem Level: 81\n",
    )
    .expect("comma bow");
    let wp = bow.weapon_props.as_ref().unwrap();
    assert_eq!(wp.phys_min, Some(414.0));
    assert_eq!(wp.phys_max, Some(1043.0));
    assert!((wp.pdps().unwrap() - ((414.0 + 1043.0) / 2.0) * 1.25).abs() < 0.01);

    // 2. CANNOT_USE_ITEM warning header stripped without corrupting base_type or mods.
    let cannot = parse_item_text(
        "You cannot use this item. Its stats will be ignored\n--------\nItem Class: Helmets\nRarity: Rare\nDoom Crown\nVile Mask\n--------\nItem Level: 80\n--------\n+90 to maximum Life\n",
    )
    .expect("cannot use");
    assert_eq!(cannot.base_type, "Vile Mask");
    assert_eq!(cannot.name.as_deref(), Some("Doom Crown"));
    assert_eq!(cannot.mods.len(), 1);

    // 3. ` — Unscalable Value`, `()`, `{ Enhancement }`, descending ranges, multi-line reminder.
    let ammy = parse_item_text(
        "Item Class: Amulets\nRarity: Rare\nFate Beads\nSolar Amulet\n--------\nRequires: Level 65, 50 Strength, 40 Dexterity, 30 Intelligence\n--------\nItem Level: 80\n--------\n{ Enhancement }\nAllocates Whirling Assault\n--------\n{ Prefix Modifier \"Tier1\" (Tier: 1) }\n+48(50-46) to Spirit — Unscalable Value\n(Reminder line 1\ncontinues on line 2)\n",
    )
    .expect("ammy");
    assert_eq!(ammy.requirements.str_req, Some(50));
    assert_eq!(ammy.requirements.dex_req, Some(40));
    assert_eq!(ammy.requirements.int_req, Some(30));
    assert_eq!(ammy.mods.len(), 2);
    assert_eq!(ammy.mods[0].kind, poe2_price_core::ModKind::Enchant);
    assert_eq!(ammy.mods[1].text, "+48 to Spirit");
    assert_eq!(ammy.mods[1].ranges, vec![(46.0, 50.0)]);

    // 4. Unique Ctrl+Alt+C flavour text not leaked as explicit mod.
    let uniq = parse_item_text(
        "Item Class: Rings\nRarity: Unique\nBlackheart\nIron Ring\n--------\nItem Level: 50\n--------\n{ Implicit Modifier }\nAdds 1 to 4 Physical Damage to Attacks\n--------\n{ Unique Modifier }\n+25(20-30) to maximum Life\n--------\nA heart of stone beats no more, even with 2 scars.\n",
    )
    .expect("unique flavour");
    assert_eq!(uniq.mods.len(), 2);

    // 5. Twice Corrupted, Unmodifiable, Sanctified disable Q20 scaling.
    let sanc = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nIron Vest\nVile Robe\n--------\nQuality: +10% (augmented)\nEnergy Shield: 300 (augmented)\n--------\nItem Level: 82\n--------\nSanctified\n",
    )
    .expect("sanctified");
    assert!(sanc.sanctified);
    assert!(sanc.is_unmodifiable());
    assert_eq!(
        sanc.armour_props
            .as_ref()
            .unwrap()
            .q20_es(sanc.quality, sanc.is_unmodifiable()),
        Some(300.0)
    );

    let twice = parse_item_text(
        "Item Class: Body Armours\nRarity: Rare\nVoid Vest\nVile Robe\n--------\nQuality: +0%\nEnergy Shield: 200\n--------\nItem Level: 82\n--------\nTwice Corrupted\n",
    )
    .expect("twice corrupted");
    assert!(twice.corrupted);
    assert!(twice.twice_corrupted);
    assert!(twice.is_unmodifiable());
}

#[test]
fn ee2_domain_local_stats_alt_ids_count_and_minion_pseudo_guard() {
    let raw_stats = r##"{
        "result": [
            {
                "id": "pseudo",
                "entries": [
                    { "id": "pseudo.pseudo_total_elemental_resistance", "text": "+#% total Elemental Resistance", "type": "pseudo" },
                    { "id": "pseudo.pseudo_total_resistance", "text": "+#% total Resistance", "type": "pseudo" }
                ]
            },
            {
                "id": "explicit",
                "entries": [
                    { "id": "explicit.as_local", "text": "#% increased Attack Speed (Local)", "type": "explicit" },
                    { "id": "explicit.as_global", "text": "#% increased Attack Speed", "type": "explicit" },
                    { "id": "explicit.crit_a", "text": "#% increased Critical Hit Chance", "type": "explicit" },
                    { "id": "explicit.crit_b", "text": "#% increased Critical Hit Chance", "type": "explicit" },
                    { "id": "explicit.es_local", "text": "#% increased Energy Shield (Local)", "type": "explicit" },
                    { "id": "explicit.es_global", "text": "#% increased Energy Shield", "type": "explicit" }
                ]
            }
        ]
    }"##;
    let db = StatDb::from_json_str(raw_stats).expect("stats");

    // Gloves Attack Speed prefers global, Sword Attack Speed prefers local.
    let as_mod = poe2_price_core::ItemMod {
        text: "12% increased Attack Speed".into(),
        values: vec![12.0],
        kind: poe2_price_core::ModKind::Explicit,
        affix: Some(poe2_price_core::AffixType::Suffix),
        tier: Some(2),
        mod_name: None,
        ranges: vec![(10.0, 14.0)],
    };
    assert_eq!(
        db.match_mod(&as_mod, "Gloves").unwrap().id,
        "explicit.as_global"
    );
    assert_eq!(
        db.match_mod(&as_mod, "Two Hand Swords").unwrap().id,
        "explicit.as_local"
    );

    // Armour ES prefers local, Weapon ES prefers global.
    let es_mod = poe2_price_core::ItemMod {
        text: "40% increased Energy Shield".into(),
        values: vec![40.0],
        kind: poe2_price_core::ModKind::Explicit,
        affix: Some(poe2_price_core::AffixType::Prefix),
        tier: Some(2),
        mod_name: None,
        ranges: vec![(35.0, 45.0)],
    };
    assert_eq!(
        db.match_mod(&es_mod, "Body Armours").unwrap().id,
        "explicit.es_local"
    );
    assert_eq!(
        db.match_mod(&es_mod, "Wands").unwrap().id,
        "explicit.es_global"
    );

    // Unmarked duplicate stat IDs populate alt_ids and serialize as count: min 1.
    let sword = parse_item_text(
        "Item Class: Two Hand Swords\nRarity: Rare\nCrit Blade\nGreatsword\n--------\nItem Level: 80\n--------\n30% increased Critical Hit Chance\n",
    )
    .expect("sword");
    let (q, rows) = build_query(
        &sword,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    let crit_row = rows
        .iter()
        .find(|r| r.stat_id == "explicit.crit_a")
        .expect("crit row");
    assert_eq!(crit_row.alt_ids, vec!["explicit.crit_b"]);
    let stats_arr = q
        .pointer("/query/stats")
        .and_then(|v| v.as_array())
        .unwrap();
    assert!(stats_arr.iter().any(|g| {
        g.get("type").and_then(|v| v.as_str()) == Some("count")
            && g.pointer("/value/min").and_then(|v| v.as_u64()) == Some(1)
            && g.get("filters")
                .and_then(|v| v.as_array())
                .is_some_and(|a| a.len() == 2)
    }));

    // Minion/Ally/Radius resistance lines do NOT pollute pseudo totals or get dropped.
    let jewel = parse_item_text(
        "Item Class: Jewels\nRarity: Rare\nMinion Gem\nRuby\n--------\nItem Level: 80\n--------\nMinions have +25% to all Elemental Resistances\n+10% to Fire Resistance\n",
    )
    .expect("jewel");
    let pseudos = db.pseudo_totals(&jewel);
    assert_eq!(
        pseudos
            .get("pseudo.pseudo_total_elemental_resistance")
            .copied(),
        Some(10.0)
    );
    assert!(db
        .is_pseudo_covered_line("Minions have +25% to all Elemental Resistances")
        .is_none());
    assert!(db
        .is_pseudo_covered_line("Allies in your Presence have +20% to Fire Resistance")
        .is_none());
}

#[test]
fn ee2_inverted_unique_no_panic_and_rare_inverted_bounds() {
    let raw_stats = r##"{
        "result": [{
            "id": "explicit",
            "entries": [
                { "id": "explicit.inc_cost", "text": "#% increased Mana Cost of Skills", "type": "explicit" }
            ]
        }]
    }"##;
    let db = StatDb::from_json_str(raw_stats).expect("stats");
    let uniq = parse_item_text(
        "Item Class: Amulets\nRarity: Unique\nTest Unique\nGold Amulet\n--------\nItem Level: 75\n--------\n{ Unique Modifier }\n35(30-40)% reduced Mana Cost of Skills\n",
    )
    .expect("uniq inverted");
    // Must not panic in clamp!
    let (uq, urows) = build_query(
        &uniq,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    assert_eq!(urows.len(), 1);
    assert!(urows[0].inverted);
    assert!(urows[0].enabled);
    assert!(urows[0].min.is_some());
    assert!(uq.pointer("/query/stats/0/filters/0/value/max").is_some());

    let rare = parse_item_text(
        "Item Class: Helmets\nRarity: Rare\nTest Helm\nIron Crown\n--------\nItem Level: 75\n--------\n25% reduced Mana Cost of Skills\n",
    )
    .expect("rare inverted");
    let (rq, rrows) = build_query(
        &rare,
        &db,
        SearchMode::Standard,
        &SearchConfig::default(),
        None,
    );
    assert_eq!(rrows.len(), 1);
    assert!(rrows[0].inverted);
    assert!(rrows[0].min.is_some_and(|v| v < 0.0));
    assert!(rq
        .pointer("/query/stats/0/filters/0/value/max")
        .is_some_and(|v| v.as_f64().unwrap() < 0.0));
}

#[test]
fn ee2_trade_gone_null_fee_tilde_price_and_junk_currency() {
    let ninja = NinjaPrices::empty("Conquerors of Wraeclast");

    // `gone: true` must be skipped.
    let gone = serde_json::json!({
        "id": "sold1",
        "gone": true,
        "listing": { "price": { "amount": 5, "currency": "exalted", "type": "~b/o" } },
        "item": { "name": "Gone Item", "typeLine": "Ruby Ring" }
    });
    assert!(poe2_price_core::trade::parse_listing_json(&gone, &ninja).is_none());

    // `"fee": null` must NOT be classified as InstantBuyout, and `~price` must be WhisperBuyout.
    let whisper = serde_json::json!({
        "id": "w1",
        "listing": {
            "fee": null,
            "price": { "amount": 10, "currency": "exalted", "type": "~price" },
            "account": { "name": "alice" }
        },
        "item": { "name": "Fixed Price", "typeLine": "Ruby Ring" }
    });
    let parsed = poe2_price_core::trade::parse_listing_json(&whisper, &ninja).expect("whisper");
    assert_eq!(parsed.buyout_kind, BuyoutKind::WhisperBuyout);

    assert!(poe2_price_core::trade::is_junk_currency("regal"));
    assert!(poe2_price_core::trade::is_junk_currency("transmute"));
    assert!(!poe2_price_core::trade::is_junk_currency("exalted"));
    assert!(!poe2_price_core::trade::is_junk_currency("chaos"));
}

#[test]
fn ee2_slots_talisman_targe_unique_sockets_trials_tablets_uncut_and_sceptre_spirit() {
    assert_eq!(poe2_price_core::normal_max_sockets("Talismans"), 2);
    assert_eq!(poe2_price_core::normal_max_sockets("Targes"), 1);

    let darkness = parse_item_text(
        "Item Class: Belts\nRarity: Unique\nDarkness Enthroned\nFine Belt\n--------\nSockets: S S\n--------\nItem Level: 75\n",
    )
    .expect("darkness");
    assert_eq!(poe2_price_core::normal_max_sockets_for_item(&darkness), 2);
    assert!(!poe2_price_core::has_exceptional_sockets(&darkness));

    let uncut = parse_item_text(
        "Item Class: Stackable Currency\nRarity: Currency\nUncut Skill Gem (Level 20)\n--------\nStack Size: 1/1\n",
    )
    .expect("uncut");
    assert_eq!(uncut.base_type, "Uncut Skill Gem");
    assert_eq!(uncut.gem_level, Some(20));

    let sceptre = parse_item_text(
        "Item Class: Sceptres\nRarity: Rare\nCommand Rod\nRattling Sceptre\n--------\nQuality: +0%\nSpirit: 100\n--------\nItem Level: 80\n",
    )
    .expect("sceptre");
    assert_eq!(sceptre.spirit, Some(100.0));
    assert_eq!(sceptre.q20_spirit(), Some(120.0));

    let db = load_stats_db();
    let cfg = SearchConfig::default();

    let (sq, _) = build_query(&sceptre, &db, SearchMode::Standard, &cfg, None);
    assert!(sq
        .pointer("/query/filters/equipment_filters/filters/spirit/min")
        .is_some());
    assert_eq!(
        sq.pointer("/query/filters/misc_filters/filters/sanctified/option"),
        Some(&serde_json::json!("false"))
    );

    let barya = parse_item_text(
        "Item Class: Trial Coins\nRarity: Normal\nDjinn Barya\n--------\nArea Level: 80\n",
    )
    .expect("barya");
    let (bq, _) = build_query(&barya, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(
        bq.pointer("/query/filters/misc_filters/filters/area_level"),
        Some(&serde_json::json!({ "min": 75, "max": 80 }))
    );

    let tablet = parse_item_text(
        "Item Class: Tablets\nRarity: Magic\nBreach Precursor Tablet\n--------\nItem Level: 80\n--------\n10% increased Quantity of Items found in your Maps\n",
    )
    .expect("tablet");
    let (tq, _) = build_query(&tablet, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(
        tq.pointer("/query/type"),
        Some(&serde_json::json!("Breach Precursor Tablet"))
    );
    assert!(tq
        .pointer("/query/filters/type_filters/filters/category")
        .is_none());

    // Waystone from base name + Pack Size: + explicit mods disabled in Standard.
    let ws = parse_item_text(
        "Item Class: Waystones\nRarity: Rare\nDeadly Map\nWaystone (Tier 14)\n--------\nPack Size: +25%\n--------\nItem Level: 79\n--------\n+20% to Fire Resistance\n",
    )
    .expect("ws");
    assert_eq!(ws.map_tier, Some(14));
    assert_eq!(ws.map_packsize, Some(25));
    let (_, wrows) = build_query(&ws, &db, SearchMode::Standard, &cfg, None);
    assert!(wrows.iter().all(|r| !r.enabled));
}
