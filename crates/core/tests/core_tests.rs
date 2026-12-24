use chrono::{Duration, Utc};
use poe2_price_core::{
    build_query, classify_item, estimate, format_price, is_magic_or_normal_crafting_base,
    parse_item_text, parse_item_text_with_bases, triage_item, BuyoutKind, Confidence, ItemRoute,
    ListingSample, ModKind, NinjaPrices, Rarity, RateLimiter, SearchConfig, SearchMode, StatDb,
    TriageBadge,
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

    let implicits: Vec<_> = item.mods.iter().filter(|m| m.kind == ModKind::Implicit).collect();
    let explicits: Vec<_> = item.mods.iter().filter(|m| m.kind == ModKind::Explicit).collect();
    assert_eq!(implicits.len(), 1, "expected 1 implicit, got {:?}", implicits);
    assert_eq!(explicits.len(), 6, "expected 6 explicits, got {:?}", explicits);

    let phys = explicits.iter().find(|m| m.text.contains("Physical Damage")).unwrap();
    assert_eq!(phys.text, "19% increased Physical Damage");
    assert_eq!(phys.tier, Some(6));
    assert_eq!(phys.values, vec![19.0]);
    assert_eq!(phys.ranges, vec![(15.0, 19.0)]);

    let dex = explicits.iter().find(|m| m.text.contains("Dexterity")).unwrap();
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
    assert_eq!(item.mods.iter().filter(|m| m.kind == ModKind::Implicit).count(), 1);
    assert_eq!(item.mods.iter().filter(|m| m.kind == ModKind::Explicit).count(), 5);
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
    assert_eq!(item.name.as_deref(), Some("Heavy Dualstring Bow of the Fox"));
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
    assert_eq!(item.armour_props.as_ref().unwrap().energy_shield, Some(310.0));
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

    let ele_id = db.pseudo.total_ele_res.as_ref().expect("ele res pseudo id missing");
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
    assert_eq!(std_q["query"]["filters"]["type_filters"]["filters"]["category"]["option"], "weapon.bow");
    assert!(std_rows.iter().any(|r| r.label.contains("reduced Attribute Requirements") && !r.enabled));
    assert!(std_rows.iter().any(|r| r.label.contains("Life per Enemy Hit") && !r.enabled));

    // Narrow: exact type, all mods enabled (including junk), quality/sockets/equipment filters included.
    let (nar_q, nar_rows) = build_query(&item, &db, SearchMode::Narrow, &cfg, None);
    assert_eq!(nar_q["query"]["type"], "Dualstring Bow");
    assert!(nar_rows.iter().all(|r| r.enabled));
    assert_eq!(nar_q["query"]["filters"]["type_filters"]["filters"]["quality"]["min"], 20);
    assert_eq!(nar_q["query"]["filters"]["equipment_filters"]["filters"]["rune_sockets"]["min"], 2);
    assert!(nar_q["query"]["filters"]["equipment_filters"]["filters"]["pdps"]["min"].as_f64().is_some());

    // Broad: category instead of exact type, "count" group with max(1, n-1) and <= 4 enabled.
    let (brd_q, brd_rows) = build_query(&item, &db, SearchMode::Broad, &cfg, None);
    assert!(brd_q["query"].get("type").is_none());
    assert_eq!(brd_q["query"]["filters"]["type_filters"]["filters"]["category"]["option"], "weapon.bow");
    let enabled_count = brd_rows.iter().filter(|r| r.enabled).count();
    assert!(enabled_count <= 4 && enabled_count >= 1);
    if enabled_count >= 2 {
        assert_eq!(brd_q["query"]["stats"][0]["type"], "count");
        assert_eq!(brd_q["query"]["stats"][0]["value"]["min"], enabled_count - 1);
    }
}

#[test]
fn estimator_dedup_anti_bait_and_time_decay() {
    let now = Utc::now();
    let samples = vec![
        // Price-fixer account with 3 bait listings
        ListingSample { price_ex: Some(0.5), indexed: Some(now), account: "fixer".into(), buyout_kind: BuyoutKind::WhisperBuyout },
        ListingSample { price_ex: Some(1.0), indexed: Some(now), account: "fixer".into(), buyout_kind: BuyoutKind::WhisperBuyout },
        ListingSample { price_ex: Some(2.0), indexed: Some(now), account: "Fixer".into(), buyout_kind: BuyoutKind::WhisperBuyout },
        // Another suspiciously low bait listing
        ListingSample { price_ex: Some(1.0), indexed: Some(now), account: "bait2".into(), buyout_kind: BuyoutKind::DumpTab },
        // 10 real recent listings around 10-14 ex
        ListingSample { price_ex: Some(10.0), indexed: Some(now - Duration::hours(1)), account: "a1".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(10.0), indexed: Some(now - Duration::hours(2)), account: "a2".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(11.0), indexed: Some(now - Duration::hours(3)), account: "a3".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(11.0), indexed: Some(now - Duration::hours(4)), account: "a4".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(12.0), indexed: Some(now - Duration::hours(5)), account: "a5".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(12.0), indexed: Some(now - Duration::hours(6)), account: "a6".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(13.0), indexed: Some(now - Duration::hours(7)), account: "a7".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(13.0), indexed: Some(now - Duration::hours(8)), account: "a8".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(14.0), indexed: Some(now - Duration::hours(9)), account: "a9".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(14.0), indexed: Some(now - Duration::hours(10)), account: "a10".into(), buyout_kind: BuyoutKind::InstantBuyout },
        // Stale overpriced listing (>5 days old)
        ListingSample { price_ex: Some(50.0), indexed: Some(now - Duration::days(6)), account: "old1".into(), buyout_kind: BuyoutKind::DumpTab },
        // Unpriced listing
        ListingSample { price_ex: None, indexed: Some(now), account: "noprice".into(), buyout_kind: BuyoutKind::DumpTab },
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
        &[ListingSample { price_ex: Some(5.0), indexed: Some(now), account: "solo".into(), buyout_kind: BuyoutKind::InstantBuyout }],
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
    use poe2_price_core::{KnnPredictor, NinjaPrices, PriceEngine, PriceSource, PriceThresholds, TradeClient};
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

    assert!(elapsed_ms < 250, "instant predict too slow: {}ms", elapsed_ms);
    assert_eq!(bow_res.source, PriceSource::LocalModel);
    assert!(bow_res.estimate.list_price_ex > 0.0);
    assert_eq!(ring_res.source, PriceSource::LocalModel);
    assert!(ring_res.estimate.list_price_ex > 5.0, "high-res life ring should price > 5 ex, got {}", ring_res.estimate.list_price_ex);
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

    let (ring_est, ring_src) = pred.predict_instant_gear(&ring, &ring_stats, &ring_pseudos, "TestLeague", Some(300.0));
    assert!(ring_src.contains("Local Trend"), "unexpected source: {}", ring_src);
    assert!(ring_est.list_price_ex >= 35.0 && ring_est.list_price_ex <= 55.0, "got {}", ring_est.list_price_ex);
    assert_eq!(ring_est.confidence, Confidence::High);

    let unique = parse_item_text(&load_fixture("unique_item.txt")).unwrap();
    let (u_est, u_src) = pred.predict_instant_gear(&unique, &[], &Default::default(), "TestLeague", Some(300.0));
    assert_eq!(u_src, "Local unique trend");
    assert!(u_est.list_price_ex >= 1170.0 && u_est.list_price_ex <= 1250.0, "got {}", u_est.list_price_ex);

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
    assert_eq!(q["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "magic");
    assert_eq!(q["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"], 80);
    assert_eq!(q["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "false");
    assert_eq!(q["query"]["filters"]["misc_filters"]["filters"]["mirrored"]["option"], "false");
    assert_eq!(q["query"]["filters"]["trade_filters"]["filters"]["collapse"]["option"], "true");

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
    assert_eq!(stun.min, Some(204.0));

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
    assert_eq!(ws_q["query"]["filters"]["map_filters"]["filters"]["map_tier"]["min"], 15);
    assert_eq!(ws_q["query"]["filters"]["map_filters"]["filters"]["map_tier"]["max"], 15);

    let es_raw = "Item Class: Body Armours\nRarity: Rare\nAstral Robe\nVile Robe\n--------\nEnergy Shield: 500\n--------\nItem Level: 82\n--------\n+80 to maximum Energy Shield\n+90 to maximum Life\n";
    let chest = parse_item_text(es_raw).expect("chest parse");
    let (es_q, es_rows) = build_query(&chest, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(es_q["query"]["filters"]["equipment_filters"]["filters"]["es"]["min"], 425.0);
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
    assert!(res.is_err(), "expected immediate fail-fast error when blocked");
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
    assert!(q["query"].get("type").is_none(), "WearableRare should search by category, not base name");
    assert_eq!(
        q["query"]["filters"]["type_filters"]["filters"]["category"]["option"],
        "weapon.twosword"
    );
    // Human-rounded breakpoints: every enabled min >= 20 should be divisible by 5 (or 10 if >= 100).
    for r in rows.iter().filter(|r| r.enabled) {
        if let Some(min_v) = r.min {
            if min_v >= 100.0 {
                assert_eq!((min_v as i64) % 10, 0, "expected multiple of 10 for {} ({})", r.label, min_v);
            } else if min_v >= 20.0 {
                assert_eq!((min_v as i64) % 5, 0, "expected multiple of 5 for {} ({})", r.label, min_v);
            }
        }
    }
    // 4+ enabled filters on weapon -> count group.
    let enabled_n = rows.iter().filter(|r| r.enabled).count();
    if enabled_n >= 4 {
        assert_eq!(q["query"]["stats"][0]["type"], "count");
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
        ListingSample { price_ex: Some(10.0), indexed: Some(now), account: "tab1".into(), buyout_kind: BuyoutKind::DumpTab },
        ListingSample { price_ex: Some(10.0), indexed: Some(now), account: "tab2".into(), buyout_kind: BuyoutKind::DumpTab },
        ListingSample { price_ex: Some(20.0), indexed: Some(now), account: "bo1".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(20.0), indexed: Some(now), account: "bo2".into(), buyout_kind: BuyoutKind::InstantBuyout },
        ListingSample { price_ex: Some(20.0), indexed: Some(now), account: "bo3".into(), buyout_kind: BuyoutKind::InstantBuyout },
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
    ninja.by_name.insert("soul core of azcapa".to_string(), 15.0);

    let bow_raw = "Item Class: Bows\nRarity: Rare\nStorm Reach\nDualstring Bow\n--------\nQuality: +10% (augmented)\nPhysical Damage: 100-200 (augmented)\nAttacks per Second: 1.2\n--------\nItem Level: 75\n--------\n40% increased Physical Damage (rune)\n--------\n100% increased Physical Damage\n";
    let bow = parse_item_text(bow_raw).unwrap();
    let norm = normalize_user_item(&bow, &ninja);
    // Two Iron Runes (20% each) inferred from 40% rune mod.
    assert_eq!(norm.socketed_names.len(), 2);
    assert_eq!(norm.socketable_value_ex, 2.0);
    assert!(norm.q20_pdps.unwrap() < 180.0 * (1.20 / 1.10), "Iron Rune should be stripped from pDPS");

    let mut listing = Listing {
        listing_id: "l1".into(),
        price_amount: 40.0,
        currency: "exalted".into(),
        price_ex: Some(40.0),
        socketable_value_ex: 0.0,
        adjusted_price_ex: Some(40.0),
        indexed: Some(Utc::now()),
        account: "seller1".into(),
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
            icon: None,
            quality: Some(20),
            sockets: 2,
            socketed_items: vec!["Soul Core of Azcapa".into()],
            implicit_mods: Vec::new(),
            rune_mods: Vec::new(),
            fractured_mods: Vec::new(),
            explicit_mods: Vec::new(),
        },
        stat_ids: Vec::new(),
        stat_values: Vec::new(),
        buyout_kind: BuyoutKind::InstantBuyout,
    };
    normalize_listing_price(&mut listing, &ninja);
    assert_eq!(listing.socketable_value_ex, 15.0);
    assert_eq!(listing.adjusted_price_ex, Some(25.0));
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
            icon: None,
            quality: None,
            sockets: 0,
            socketed_items: Vec::new(),
            implicit_mods: Vec::new(),
            rune_mods: Vec::new(),
            fractured_mods: Vec::new(),
            explicit_mods: Vec::new(),
        },
        stat_ids: Vec::new(),
        stat_values: Vec::new(),
        buyout_kind: bk,
    };

    let t0 = now - Duration::minutes(10);
    let snap1 = vec![
        mk("sold1", "alice", 20.0, BuyoutKind::InstantBuyout),
        mk("dump1", "bob", 10.0, BuyoutKind::DumpTab),
        mk("dump2", "bob", 11.0, BuyoutKind::DumpTab),
        mk("dump3", "bob", 12.0, BuyoutKind::DumpTab),
        mk("keep1", "carol", 25.0, BuyoutKind::InstantBuyout),
    ];
    assert!(tracker.ingest_snapshot("Test", "q1", "Rings", &snap1, t0).is_empty());

    let snap2 = vec![mk("keep1", "carol", 25.0, BuyoutKind::InstantBuyout)];
    let sales = tracker.ingest_snapshot("Test", "q1", "Rings", &snap2, now);
    // Alice's InstantBuyout is LikelySold; Bob's 3 simultaneous disappearances are ExpiredOrDelisted.
    assert_eq!(sales.len(), 1);
    assert_eq!(sales[0].listing_id, "sold1");

    let mut est = estimate(&[ListingSample { price_ex: Some(20.0), indexed: Some(now), account: "a".into(), buyout_kind: BuyoutKind::InstantBuyout }], now);
    let prev_qs = est.quick_sell_ex;
    apply_velocity_adjustment(&mut est, &VelocitySignal { velocity_48h_pct: Some(-25.0), sample_count: 6, label: "▼ -25% (48h)".into() });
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
    let (lq25, lq50, lq75, ln) = model.predict("Test", SlotGroup::Weapon, &low_feat).expect("low pred");
    let (hq25, hq50, hq75, hn) = model.predict("Test", SlotGroup::Weapon, &high_feat).expect("high pred");
    assert!(t0.elapsed() < std::time::Duration::from_millis(5));
    assert_eq!(ln, 24);
    assert_eq!(hn, 24);
    assert!(lq25 <= lq50 && lq50 <= lq75);
    assert!(hq25 <= hq50 && hq50 <= hq75);
    assert!(hq50 > lq50 * 5.0, "expected high-DPS bow ({}) >> low-DPS ({})", hq50, lq50);
}
