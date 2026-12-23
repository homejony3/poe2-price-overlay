use chrono::{Duration, Utc};
use poe2_price_core::{
    build_query, estimate, format_price, parse_item_text, parse_item_text_with_bases,
    Confidence, ListingSample, ModKind, Rarity, SearchConfig, SearchMode, StatDb,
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

    // Standard: exact type, "and" stats group, junk excluded.
    let (std_q, std_rows) = build_query(&item, &db, SearchMode::Standard, &cfg, None);
    assert_eq!(std_q["query"]["type"], "Dualstring Bow");
    assert_eq!(std_q["query"]["stats"][0]["type"], "and");
    assert!(std_rows.iter().any(|r| r.label.contains("reduced Attribute Requirements") && !r.enabled));
    assert!(std_rows.iter().any(|r| r.label.contains("Life per Enemy Hit") && !r.enabled));

    // Narrow: exact type, all mods enabled (including junk), quality/sockets/equipment filters included.
    let (nar_q, nar_rows) = build_query(&item, &db, SearchMode::Narrow, &cfg, None);
    assert_eq!(nar_q["query"]["type"], "Dualstring Bow");
    assert!(nar_rows.iter().all(|r| r.enabled));
    assert_eq!(nar_q["query"]["filters"]["misc_filters"]["filters"]["quality"]["min"], 20);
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
        ListingSample { price_ex: Some(0.5), indexed: Some(now), account: "fixer".into() },
        ListingSample { price_ex: Some(1.0), indexed: Some(now), account: "fixer".into() },
        ListingSample { price_ex: Some(2.0), indexed: Some(now), account: "Fixer".into() },
        // Another suspiciously low bait listing
        ListingSample { price_ex: Some(1.0), indexed: Some(now), account: "bait2".into() },
        // 10 real recent listings around 10-14 ex
        ListingSample { price_ex: Some(10.0), indexed: Some(now - Duration::hours(2)), account: "a1".into() },
        ListingSample { price_ex: Some(10.0), indexed: Some(now - Duration::hours(3)), account: "a2".into() },
        ListingSample { price_ex: Some(11.0), indexed: Some(now - Duration::hours(4)), account: "a3".into() },
        ListingSample { price_ex: Some(11.0), indexed: Some(now - Duration::hours(5)), account: "a4".into() },
        ListingSample { price_ex: Some(12.0), indexed: Some(now - Duration::hours(6)), account: "a5".into() },
        ListingSample { price_ex: Some(12.0), indexed: Some(now - Duration::hours(7)), account: "a6".into() },
        ListingSample { price_ex: Some(13.0), indexed: Some(now - Duration::hours(8)), account: "a7".into() },
        ListingSample { price_ex: Some(13.0), indexed: Some(now - Duration::hours(9)), account: "a8".into() },
        ListingSample { price_ex: Some(14.0), indexed: Some(now - Duration::hours(10)), account: "a9".into() },
        ListingSample { price_ex: Some(14.0), indexed: Some(now - Duration::hours(11)), account: "a10".into() },
        // Stale overpriced listing (>5 days old)
        ListingSample { price_ex: Some(50.0), indexed: Some(now - Duration::days(6)), account: "old1".into() },
        // Unpriced listing
        ListingSample { price_ex: None, indexed: Some(now), account: "noprice".into() },
    ];

    let est = estimate(&samples, now);
    assert_eq!(est.n_raw, samples.len());
    assert_eq!(est.n_used, 11); // 10 real + 1 old; fixer/bait2 removed!
    assert!(est.quick_sell_ex >= 10.0 && est.quick_sell_ex <= 11.5);
    assert!(est.list_price_ex >= 10.0 && est.list_price_ex <= 12.5);
    assert!(est.high_ex >= 12.5 && est.high_ex <= 15.0);
    assert_eq!(est.confidence, Confidence::High);
    assert!(est.notes.iter().any(|n| n.contains("suspicious low")));
}

#[test]
fn estimator_edge_cases_and_format() {
    let now = Utc::now();
    let empty = estimate(&[], now);
    assert_eq!(empty.confidence, Confidence::None);
    assert_eq!(empty.n_used, 0);

    let one = estimate(
        &[ListingSample { price_ex: Some(5.0), indexed: Some(now), account: "solo".into() }],
        now,
    );
    assert_eq!(one.confidence, Confidence::Low);
    assert_eq!(one.list_price_ex, 5.0);

    assert_eq!(format_price(300.0, Some(300.0)), "1.0 div (300 ex)");
    assert_eq!(format_price(5.5, Some(300.0)), "5.5 ex");
    assert_eq!(format_price(60.0, Some(300.0)), "60 ex (0.20 div)");
}
