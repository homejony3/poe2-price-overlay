use poe2_price_core::{
    app_data_dir, format_price, parse_item_text_with_bases, KnnPredictor, NinjaPrices, PriceEngine,
    PriceThresholds, SearchConfig, SearchMode, StatDb, TradeClient,
};
use std::env;
use std::fs;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: price_check <item_file> [standard|narrow|broad]");
        std::process::exit(1);
    }

    let file = &args[1];
    let mode = match args.get(2).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("narrow") => SearchMode::Narrow,
        Some("broad") => SearchMode::Broad,
        _ => SearchMode::Standard,
    };

    let raw = fs::read_to_string(file).expect("failed to read item file");
    let data_dir = app_data_dir();
    let cache_dir = data_dir.join("cache");
    let obs_path = data_dir.join("data").join("observations.jsonl");
    let league = "Conquerors of Wraeclast".to_string();

    let trade = Arc::new(TradeClient::new().expect("failed to build trade client"));
    let stats = StatDb::load_or_refresh(trade.http(), &cache_dir, false)
        .await
        .expect("failed to load stats");
    let ninja = NinjaPrices::load_or_refresh(trade.http(), &cache_dir, &league, false).await;
    let knn = KnnPredictor::load(obs_path);

    let item = parse_item_text_with_bases(&raw, &stats.base_types).expect("failed to parse item");
    println!(
        "Item: {} | class={} | rarity={:?} | ilvl={:?} | mods={}",
        item.display_name(),
        item.item_class,
        item.rarity,
        item.ilvl,
        item.mods.len()
    );
    println!(
        "Market: {} stats, divine={:?} ex, ninja_items={}",
        stats.total_stats,
        ninja.divine_in_ex,
        ninja.by_name.len()
    );

    let engine = PriceEngine::new(
        trade,
        stats,
        ninja,
        knn,
        league,
        SearchConfig::default(),
        PriceThresholds::default(),
        30,
        cache_dir,
    );

    let res = engine.check(item, mode, None).await;
    if let Some(q) = &res.query_json {
        println!("Query:\n{}", serde_json::to_string_pretty(q).unwrap());
    }
    println!("Source: {}", res.source.label());
    if let Some(err) = &res.error {
        println!("Error: {}", err);
    }
    println!(
        "Estimate: quick={} | list={} | high={} | conf={} ({}/{})",
        format_price(res.estimate.quick_sell_ex, res.divine_in_ex),
        format_price(res.estimate.list_price_ex, res.divine_in_ex),
        format_price(res.estimate.high_ex, res.divine_in_ex),
        res.estimate.confidence.label(),
        res.estimate.n_used,
        res.estimate.n_raw,
    );
    for note in &res.estimate.notes {
        println!("  note: {}", note);
    }
    println!("Recommendation: {}", res.recommendation);
    println!("Search total: {}", res.search_total);
    if let Some(url) = &res.trade_url {
        println!("Trade URL: {}", url);
    }
    for l in res.listings.iter().take(5) {
        println!(
            "  - {} {} (ex={:?}) by {}",
            l.price_amount, l.currency, l.price_ex, l.account
        );
    }
}
