pub mod categories;
pub mod classifier;
mod equipped;
pub mod estimate;
pub mod item;
pub mod ml;
pub mod ninja;
pub mod normalizer;
pub mod observations;
pub mod parser;
pub mod pricing;
pub mod query;
pub mod ratelimit;
pub mod stats;
pub mod trade;
mod validation;
pub mod velocity;

pub use categories::trade_category_for_item_class;
pub use classifier::{
    catalyst_matches_mod, classify_item, detect_item_archetype, has_exceptional_sockets,
    is_off_archetype_mod, is_safe_auto_skip_trash, is_safe_auto_skip_unique, mod_offensive_side,
    normal_max_sockets, normal_max_sockets_for_item, slot_mod_weight, slot_mod_weight_scored,
    slot_mod_weight_with_meta, triage_item, ItemArchetype, ItemRoute, MetaWeightContext,
    TriageBadge, TriageReport,
};
pub use estimate::{
    estimate, format_price, format_price_market, format_price_short, format_price_short_market,
    format_price_tooltip, format_range_tooltip, should_display_chaos, Confidence, ListingSample,
    PriceEstimate,
};
pub use item::{
    AffixType, ArmourProps, ItemMod, ModKind, ParsedItem, Rarity, Requirements, WeaponProps,
};
pub use ml::{
    extract_listing_features, extract_slot_features, summarize_mod_lines, LocalMlModel,
    SlotGbdtModel, SlotGroup, FEATURE_DIM,
};
pub use ninja::{parse_build_index_state, BuildMetaSnapshot, NinjaPrices};
pub use normalizer::{
    lookup_socketable, normalize_listing_price, normalize_user_item, NormalizedItemSummary,
    SocketableSpec, SOCKETABLE_TABLE,
};
pub use observations::{
    ClassTrend, KnnPredictor, MarketModel, Observation, StatTrend, UniquePriceEntry,
};
pub use parser::{parse_item_text, parse_item_text_with_bases, strip_markup, ParseError};
pub use pricing::{
    build_harvest_slice_query, compute_recommendation, compute_recommendation_market,
    extract_item_features, filter_listing_pool, filters_loosened_vs_live, listing_matches_filter,
    rarity_label, score_listing_similarity, FloorBracket, FloorSubsetCandidate, FloorSubsetResult,
    PriceEngine, PriceResult, PriceSource, PriceThresholds,
};
pub use query::{
    build_query, build_query_with_meta, find_unmatched_mods, has_dual_preset, is_junk_stat,
    is_magic_or_normal_crafting_base, max_useful_ilvl, unique_roll_filters, FilterRow,
    HybridStatPart, SearchConfig, SearchMode, TradeCurrency,
};
pub use ratelimit::{RateLimitStatus, RateLimiter, RateLimiterSnapshot, RateRule};
pub use stats::{app_data_dir, PseudoIds, StatDb, StatMatch, DEFAULT_USER_AGENT};
pub use trade::{
    count_distinct_priced_sellers, parse_listing_json, BuyoutKind, ItemSummary, Listing,
    SearchResult, SellerStatus, TradeClient, TradeError, CACHE_TTL_LONG,
};
pub use validation::{
    AskComparison, VALIDATION_MIN_MINUTES, VALIDATION_MIN_SELLERS, VALIDATION_WINDOW_HOURS,
};
pub use velocity::{
    apply_velocity_adjustment, ActiveListingRecord, ClearanceKind, ClearedSale, VelocitySignal,
    VelocityTracker,
};
