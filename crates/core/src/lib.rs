pub mod categories;
pub mod classifier;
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
pub mod velocity;

pub use categories::trade_category_for_item_class;
pub use classifier::{
    classify_item, detect_item_archetype, has_exceptional_sockets, is_off_archetype_mod,
    normal_max_sockets, slot_mod_weight, triage_item, ItemArchetype, ItemRoute, TriageBadge,
    TriageReport,
};
pub use estimate::{estimate, format_price, format_price_short, Confidence, ListingSample, PriceEstimate};
pub use item::{AffixType, ArmourProps, ItemMod, ModKind, ParsedItem, Rarity, Requirements, WeaponProps};
pub use ml::{extract_listing_features, extract_slot_features, summarize_mod_lines, LocalMlModel, SlotGbdtModel, SlotGroup, FEATURE_DIM};
pub use ninja::NinjaPrices;
pub use normalizer::{lookup_socketable, normalize_listing_price, normalize_user_item, NormalizedItemSummary, SocketableSpec, SOCKETABLE_TABLE};
pub use observations::{ClassTrend, KnnPredictor, MarketModel, Observation, StatTrend, UniquePriceEntry};
pub use parser::{parse_item_text, parse_item_text_with_bases, strip_markup, ParseError};
pub use pricing::{compute_recommendation, extract_item_features, rarity_label, score_listing_similarity, PriceEngine, PriceResult, PriceSource, PriceThresholds};
pub use query::{build_query, is_junk_stat, is_magic_or_normal_crafting_base, max_useful_ilvl, FilterRow, SearchConfig, SearchMode};
pub use ratelimit::{RateLimiter, RateRule};
pub use stats::{app_data_dir, PseudoIds, StatDb, StatMatch, DEFAULT_USER_AGENT};
pub use trade::{parse_listing_json, BuyoutKind, ItemSummary, Listing, SearchResult, TradeClient, TradeError};
pub use velocity::{apply_velocity_adjustment, ActiveListingRecord, ClearanceKind, ClearedSale, VelocitySignal, VelocityTracker};
