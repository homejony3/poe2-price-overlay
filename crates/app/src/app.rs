use crate::auth;
use crate::config::AppConfig;
use crate::icons::{self, IconCache};
use crate::theme;
use crate::tray;
use crate::win;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke};
use global_hotkey::GlobalHotKeyManager;
use poe2_price_core::{
    app_data_dir, filter_listing_pool, format_price, format_price_market, format_price_short,
    format_price_short_market, format_price_tooltip, format_range_tooltip, has_dual_preset,
    is_magic_or_normal_crafting_base, is_safe_auto_skip_trash, is_safe_auto_skip_unique,
    parse_item_text_with_bases, rarity_label, should_display_chaos, triage_item, BuyoutKind,
    Confidence, FilterRow, FloorBracket, ItemRoute, Listing, ParsedItem, PriceEngine,
    PriceEstimate, PriceResult, PriceSource, Rarity, RateLimitStatus, SearchMode, SellerStatus,
    TradeClient, TradeCurrency, TriageBadge, VALIDATION_MIN_MINUTES, VALIDATION_MIN_SELLERS,
    VALIDATION_WINDOW_HOURS,
};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Item,
    Session,
    Settings,
}

#[derive(Debug)]
pub struct SessionJob {
    pub id: u64,
    pub item: ParsedItem,
}

pub enum AppEvent {
    PriceCheck {
        raw_text: String,
        game_hwnd: Option<isize>,
    },
    PriceResult {
        seq: u64,
        result: Box<PriceResult>,
    },
    SessionQueued {
        id: u64,
        item: Box<ParsedItem>,
        raw_text: String,
        instant: Box<PriceResult>,
    },
    SessionPriced {
        id: u64,
        result: Box<PriceResult>,
    },
    MarketRefreshed {
        stats_count: usize,
        divine_in_ex: Option<f64>,
        chaos_in_ex: Option<f64>,
        ninja_count: usize,
        leagues: Vec<String>,
        error: Option<String>,
    },
    TrendsSynced {
        added: usize,
        total: usize,
        error: Option<String>,
    },
    ObsCountUpdated(usize),
    LoginFinished {
        attempt: u64,
        result: Result<String, String>,
    },
    FracturedFloorResult {
        seq: u64,
        estimate: Option<PriceEstimate>,
    },
    FloorBracketResult {
        seq: u64,
        bracket: Option<FloorBracket>,
        error: Option<String>,
    },
    FocusTab(Option<Tab>),
    ClearSession,
    Toast(String),
    Quit,
}

#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub id: u64,
    pub item: ParsedItem,
    pub status: SessionItemStatus,
    pub list_price_ex: Option<f64>,
    pub quick_sell_ex: Option<f64>,
    pub confidence: Confidence,
    pub recommendation: String,
    pub source: Option<PriceSource>,
    pub icon_url: Option<String>,
    pub raw_text: String,
    pub last_result: Option<PriceResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionItemStatus {
    Pending,
    Pricing,
    Done,
    Error(String),
}

#[derive(Clone, Copy)]
struct ActiveWindowResize {
    edge: win::ResizeEdge,
    start_cursor: (i32, i32),
    start_rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
}

pub struct OverlayApp {
    _hotkey_manager: Option<GlobalHotKeyManager>,
    pub config: AppConfig,
    pub rt: tokio::runtime::Handle,
    pub engine_slot: Arc<RwLock<Arc<PriceEngine>>>,
    pub trade: Arc<TradeClient>,
    pub tx: Sender<AppEvent>,
    pub rx: Receiver<AppEvent>,
    pub session_queue_tx: tokio::sync::mpsc::UnboundedSender<SessionJob>,
    pub hwnd: Arc<AtomicIsize>,
    pub capture_enabled: Arc<AtomicBool>,
    pub restore_clipboard: Arc<AtomicBool>,
    pub background_harvest: Arc<AtomicBool>,
    pub hide_on_focus_loss: Arc<AtomicBool>,
    icon_cache: IconCache,

    active_tab: Tab,
    last_game_hwnd: Option<isize>,
    was_focused: bool,
    toast: Option<(String, Instant)>,

    // Item tab state
    loading: bool,
    last_check_ms: Option<u128>,
    current_seq: u64,
    current_item: Option<ParsedItem>,
    current_result: Option<PriceResult>,
    current_mode: SearchMode,
    use_pseudo: bool,
    instant_buyout_only: bool,
    base_preset_override: Option<bool>,
    pinned: bool,
    last_activity_at: Instant,
    last_ninja_refresh_at: Instant,
    selected_listing_idx: Option<usize>,
    expanded_for_compare: bool,
    pre_compare_width: i32,
    layout_gen: u64,
    last_saved_win_px: (i32, i32),
    active_resize: Option<ActiveWindowResize>,
    active_price_task: Option<tokio::task::JoinHandle<()>>,
    local_filter_dirty: bool,
    editable_filters: Vec<FilterRow>,
    paste_buffer: String,
    paste_error: Option<String>,

    // Session tab state
    next_session_id: u64,
    session_items: Vec<SessionEntry>,
    last_export_msg: Option<String>,

    // Settings tab state
    available_leagues: Vec<String>,
    stats_count: usize,
    ninja_count: usize,
    obs_count: usize,
    divine_in_ex: Option<f64>,
    chaos_in_ex: Option<f64>,
    ninja_last_update: String,
    market_refreshing: bool,
    trends_syncing: bool,
    login_task: Option<tokio::task::JoinHandle<()>>,
    login_attempt: u64,
    manual_session: String,
    sign_out_pending: bool,
    settings_msg: Option<String>,
}

impl OverlayApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ctx: egui::Context,
        config: AppConfig,
        rt: tokio::runtime::Handle,
        hotkey_manager: Option<GlobalHotKeyManager>,
        trade: Arc<TradeClient>,
        engine_slot: Arc<RwLock<Arc<PriceEngine>>>,
        session_queue_tx: tokio::sync::mpsc::UnboundedSender<SessionJob>,
        hwnd: Arc<AtomicIsize>,
        capture_enabled: Arc<AtomicBool>,
        restore_clipboard: Arc<AtomicBool>,
        background_harvest: Arc<AtomicBool>,
        hide_on_focus_loss: Arc<AtomicBool>,
        tx: Sender<AppEvent>,
        rx: Receiver<AppEvent>,
        startup_warning: Option<String>,
    ) -> Self {
        theme::apply_poe2_theme(&ctx);
        ctx.set_zoom_factor(config.ui_scale.clamp(0.75, 1.35));

        let engine = engine_slot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let stats_count = engine
            .stats
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .total_stats;
        let obs_count = engine.observation_count();
        let (ninja_count, divine_in_ex, chaos_in_ex, ninja_last_update) = {
            let n = engine.ninja.read().unwrap_or_else(|e| e.into_inner());
            let upd = n
                .last_fetched_utc
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "Not loaded yet".to_string());
            (n.by_name.len(), n.divine_in_ex, n.chaos_in_ex(), upd)
        };

        let available_leagues = vec![
            config.league.clone(),
            "Conquerors of Wraeclast".to_string(),
            "HC Conquerors of Wraeclast".to_string(),
            "Standard".to_string(),
            "Hardcore".to_string(),
        ];
        let mut leagues_dedup = Vec::new();
        for l in available_leagues {
            if !leagues_dedup.contains(&l) {
                leagues_dedup.push(l);
            }
        }

        let icon_cache = IconCache::new(app_data_dir().join("cache").join("icons"));

        let instant_buyout_only = config.listing_status == "securable";
        let pre_compare_width = config.overlay_width.round() as i32;
        let mut app = Self {
            _hotkey_manager: hotkey_manager,
            config,
            rt,
            engine_slot,
            trade,
            tx,
            rx,
            session_queue_tx,
            hwnd,
            capture_enabled,
            restore_clipboard,
            background_harvest,
            hide_on_focus_loss,
            icon_cache,
            active_tab: Tab::Item,
            last_game_hwnd: None,
            was_focused: false,
            toast: startup_warning.map(|w| (w, Instant::now() + Duration::from_secs(6))),
            loading: false,
            last_check_ms: None,
            current_seq: 0,
            current_item: None,
            current_result: None,
            current_mode: SearchMode::Standard,
            use_pseudo: true,
            instant_buyout_only,
            base_preset_override: None,
            pinned: false,
            last_activity_at: Instant::now(),
            last_ninja_refresh_at: Instant::now(),
            selected_listing_idx: None,
            expanded_for_compare: false,
            pre_compare_width,
            layout_gen: 0,
            last_saved_win_px: (0, 0),
            active_resize: None,
            active_price_task: None,
            local_filter_dirty: false,
            editable_filters: Vec::new(),
            paste_buffer: String::new(),
            paste_error: None,
            next_session_id: 1,
            session_items: Vec::new(),
            last_export_msg: None,
            available_leagues: leagues_dedup,
            stats_count,
            ninja_count,
            obs_count,
            divine_in_ex,
            chaos_in_ex,
            ninja_last_update,
            market_refreshing: false,
            trends_syncing: false,
            login_task: None,
            login_attempt: 0,
            manual_session: String::new(),
            sign_out_pending: false,
            settings_msg: None,
        };

        app.trigger_market_refresh(false, ctx);
        app
    }

    fn current_engine(&self) -> Arc<PriceEngine> {
        self.engine_slot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn resolve_named_icon(
        &mut self,
        name: &str,
        live_url: Option<&str>,
        allow_poe2db: bool,
        ctx: &egui::Context,
    ) -> Option<egui::TextureId> {
        let eng = self.current_engine();
        let direct_url = live_url
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                eng.stats
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .lookup_static_image(name)
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                eng.ninja
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .lookup_image(name)
                    .map(|s| s.to_string())
            });
        let poe2db_name = (direct_url.is_none() && allow_poe2db).then(|| name.to_string());
        self.icon_cache.get_or_request(
            name,
            direct_url,
            poe2db_name,
            self.trade.http(),
            &self.rt,
            ctx,
        )
    }

    fn resolve_item_icon(
        &mut self,
        item: &ParsedItem,
        live_url: Option<&str>,
        ctx: &egui::Context,
    ) -> Option<egui::TextureId> {
        let key = if item.rarity == Rarity::Unique {
            item.name.as_deref().unwrap_or(&item.base_type)
        } else {
            &item.base_type
        };
        let eng = self.current_engine();
        let direct_url = live_url
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                let st = eng.stats.read().unwrap_or_else(|e| e.into_inner());
                st.lookup_static_image(key)
                    .or_else(|| st.lookup_static_image(&item.base_type))
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                let n = eng.ninja.read().unwrap_or_else(|e| e.into_inner());
                n.lookup_image(key)
                    .or_else(|| n.lookup_image(&item.base_type))
                    .map(|s| s.to_string())
            });
        let poe2db_name = direct_url.is_none().then(|| key.to_string());
        self.icon_cache.get_or_request(
            key,
            direct_url,
            poe2db_name,
            self.trade.http(),
            &self.rt,
            ctx,
        )
    }

    fn start_ggg_login(&mut self, ctx: egui::Context) {
        if self.login_task.is_some() {
            return;
        }
        self.login_attempt = self.login_attempt.wrapping_add(1);
        let attempt = self.login_attempt;
        self.settings_msg = Some("Opening Path of Exile login window…".to_string());
        let tx = self.tx.clone();
        self.login_task = Some(self.rt.spawn(async move {
            let result = auth::run_interactive_login().await;
            let _ = tx.send(AppEvent::LoginFinished { attempt, result });
            ctx.request_repaint();
        }));
    }

    fn cancel_ggg_login(&mut self) {
        if let Some(task) = self.login_task.take() {
            task.abort();
        }
    }

    fn save_session(&mut self, sid: &str) -> Result<(), String> {
        self.config.set_session(sid)?;
        self.trade
            .set_poesessid(self.config.session().map(str::to_owned));
        self.sign_out_pending = false;
        Ok(())
    }

    fn sign_out(&mut self) {
        self.cancel_ggg_login();
        self.manual_session.clear();
        self.trade.set_poesessid(None);
        let session_removed = self.config.clear_session().is_ok();
        let profile_removed = auth::clear_auth_profile().is_ok();
        self.sign_out_pending = !session_removed || !profile_removed;
        let message = if !session_removed {
            "Signed out for this run. Could not remove the saved session. Retry Sign Out."
        } else if !profile_removed {
            "Signed out. Could not remove the previous browser profile. Retry Sign Out."
        } else {
            "Signed out"
        };
        self.settings_msg = Some(message.to_string());
        self.set_toast(message, 4);
    }

    fn set_toast(&mut self, msg: impl Into<String>, secs: u64) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(secs)));
    }

    fn trigger_market_refresh(&mut self, force: bool, ctx: egui::Context) {
        if self.market_refreshing {
            return;
        }
        self.market_refreshing = true;
        let engine = self.current_engine();
        let trade = self.trade.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let leagues = trade
                .fetch_leagues_cached(&engine.cache_dir)
                .await
                .unwrap_or_default();
            match engine.refresh_market(force).await {
                Ok((stats_count, divine_in_ex)) => {
                    let (ninja_count, chaos_in_ex) = {
                        let n = engine.ninja.read().unwrap_or_else(|e| e.into_inner());
                        (n.by_name.len(), n.chaos_in_ex())
                    };
                    let _ = tx.send(AppEvent::MarketRefreshed {
                        stats_count,
                        divine_in_ex,
                        chaos_in_ex,
                        ninja_count,
                        leagues,
                        error: None,
                    });
                }
                Err(err) => {
                    let (div, chaos, ncnt) = {
                        let n = engine.ninja.read().unwrap_or_else(|e| e.into_inner());
                        (n.divine_in_ex, n.chaos_in_ex(), n.by_name.len())
                    };
                    let _ = tx.send(AppEvent::MarketRefreshed {
                        stats_count: engine
                            .stats
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .total_stats,
                        divine_in_ex: div,
                        chaos_in_ex: chaos,
                        ninja_count: ncnt,
                        leagues,
                        error: Some(err),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn trigger_sync_trends(&mut self, ctx: egui::Context) {
        if self.trends_syncing {
            return;
        }
        self.trends_syncing = true;
        self.settings_msg = Some("Syncing market trends (5 small queries)...".to_string());
        let engine = self.current_engine();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            match engine.sync_market_trends().await {
                Ok((added, total)) => {
                    let _ = tx.send(AppEvent::TrendsSynced {
                        added,
                        total,
                        error: None,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::TrendsSynced {
                        added: 0,
                        total: engine.observation_count(),
                        error: Some(err),
                    });
                }
            }
            ctx.request_repaint();
        });
    }

    fn start_price_check(
        &mut self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        ctx: &egui::Context,
        also_add_to_session: bool,
        force_live: bool,
    ) {
        self.active_tab = Tab::Item;
        if let Some(h) = self.active_price_task.take() {
            h.abort();
        }
        self.current_seq += 1;
        let seq = self.current_seq;
        self.last_activity_at = Instant::now();
        let same_item = self
            .current_item
            .as_ref()
            .is_some_and(|prev| prev.raw_text == item.raw_text);
        if !same_item {
            self.base_preset_override = None;
        }
        self.current_mode = mode;
        self.current_item = Some(item.clone());
        self.selected_listing_idx = None;
        self.local_filter_dirty = false;
        self.paste_error = None;

        let engine = self.current_engine();

        let mut cfg_override = self.config.search_config();
        cfg_override.use_pseudo = self.use_pseudo;
        cfg_override.force_base_preset = self.base_preset_override;
        cfg_override.listing_status = if self.instant_buyout_only {
            "securable".to_string()
        } else {
            "any".to_string()
        };

        let t0 = Instant::now();
        let mut instant = engine.predict_instant_with_filters(
            &item,
            mode,
            Some(&cfg_override),
            overrides.clone(),
        );
        self.last_check_ms = Some(t0.elapsed().as_millis());
        self.editable_filters = instant.filters.clone();
        self.divine_in_ex = instant.divine_in_ex.or(self.divine_in_ex);
        let is_ninja = instant.source == PriceSource::Ninja;
        let has_unique_roll_filters =
            !poe2_price_core::unique_roll_filters(&item, &instant.filters).is_empty();
        let smart_skip = !force_live
            && self.config.smart_live_refine
            && !has_unique_roll_filters
            && instant.estimate.confidence == Confidence::High
            && !is_magic_or_normal_crafting_base(&item);
        let safe_skip_trash = !force_live
            && overrides.is_none()
            && is_safe_auto_skip_trash(&item, &instant.triage, instant.estimate.list_price_ex);
        let safe_skip_unique = !force_live
            && overrides.is_none()
            && !has_unique_roll_filters
            && instant.triage.route == ItemRoute::Unique
            && instant.source == PriceSource::LocalModel
            && {
                let n = engine.ninja.read().unwrap_or_else(|e| e.into_inner());
                n.lookup_stash_item(&item)
                    .is_some_and(|(fl, _)| is_safe_auto_skip_unique(&item, fl, n.divine_in_ex))
            };
        if safe_skip_trash {
            instant.estimate.notes.insert(
                0,
                "Skipped live search (low-tier triage) — click Live to check Trade2".to_string(),
            );
        } else if safe_skip_unique {
            instant.source = PriceSource::Ninja;
            instant.estimate.notes =
                vec!["poe.ninja floor (average roll) — click Live to check Trade2".to_string()];
        }
        let will_live_search = !((is_ninja && overrides.as_ref().is_none_or(Vec::is_empty))
            || smart_skip
            || safe_skip_trash
            || safe_skip_unique)
            && (force_live || self.config.auto_live_search);
        if also_add_to_session {
            self.enqueue_session_item(item.clone(), item.raw_text.clone(), false);
        }
        self.apply_result_to_session(&item.raw_text, &instant, will_live_search);
        self.current_result = Some(instant);

        if !will_live_search {
            self.loading = false;
            return;
        }

        self.loading = true;
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();
        let handle = self.rt.spawn(async move {
            let result = engine
                .check_with_config(item, mode, overrides, Some(cfg_override))
                .await;
            let _ = tx.send(AppEvent::PriceResult {
                seq,
                result: Box::new(result),
            });
            ctx_clone.request_repaint();
        });
        self.active_price_task = Some(handle);
    }

    fn enqueue_session_item(&mut self, item: ParsedItem, raw_text: String, auto_queue: bool) {
        if let Some(pos) = self
            .session_items
            .iter()
            .position(|e| e.raw_text == raw_text)
        {
            let existing = self.session_items.remove(pos);
            self.session_items.push(existing);
            return;
        }
        let id = self.next_session_id;
        self.next_session_id += 1;
        let status = if auto_queue && self.config.auto_price_session {
            SessionItemStatus::Pricing
        } else {
            SessionItemStatus::Pending
        };
        self.session_items.push(SessionEntry {
            id,
            item: item.clone(),
            status,
            list_price_ex: None,
            quick_sell_ex: None,
            confidence: Confidence::None,
            recommendation: "Queued...".to_string(),
            source: None,
            icon_url: None,
            raw_text,
            last_result: None,
        });
        if auto_queue && self.config.auto_price_session {
            let _ = self.session_queue_tx.send(SessionJob { id, item });
        }
    }

    fn apply_result_to_session(
        &mut self,
        raw_text: &str,
        result: &PriceResult,
        still_refining: bool,
    ) {
        let icon_url = result
            .listings
            .first()
            .and_then(|l| l.item_summary.icon.clone());
        if let Some(entry) = self
            .session_items
            .iter_mut()
            .find(|e| e.raw_text == raw_text)
        {
            entry.status = if let Some(err) = &result.error {
                SessionItemStatus::Error(err.clone())
            } else if still_refining {
                SessionItemStatus::Pricing
            } else {
                SessionItemStatus::Done
            };
            entry.list_price_ex =
                (result.estimate.list_price_ex > 0.0).then_some(result.estimate.list_price_ex);
            entry.quick_sell_ex =
                (result.estimate.quick_sell_ex > 0.0).then_some(result.estimate.quick_sell_ex);
            entry.confidence = result.estimate.confidence;
            entry.recommendation = result.recommendation.clone();
            entry.source = Some(result.source);
            if icon_url.is_some() {
                entry.icon_url = icon_url;
            }
            entry.last_result = Some(result.clone());
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                AppEvent::PriceCheck {
                    raw_text,
                    game_hwnd,
                } => {
                    if game_hwnd.is_some() {
                        self.last_game_hwnd = game_hwnd;
                    }
                    let bases = self.current_engine().base_types();
                    match parse_item_text_with_bases(&raw_text, &bases) {
                        Ok(item) => {
                            self.start_price_check(
                                item,
                                SearchMode::Standard,
                                None,
                                ctx,
                                true,
                                false,
                            );
                        }
                        Err(err) => {
                            self.set_toast(format!("Parse error: {}", err), 4);
                        }
                    }
                }
                AppEvent::PriceResult { seq, result } => {
                    let mut result = *result;
                    self.obs_count = self.current_engine().observation_count();
                    if seq == self.current_seq {
                        if result.error.is_none() {
                            if let Some(prev) = self.current_result.as_ref() {
                                if prev.item.raw_text == result.item.raw_text
                                    && prev.same_listing_currency(&result)
                                    && !prev.listing_pool.is_empty()
                                {
                                    let mut seen: std::collections::HashSet<String> = result
                                        .listing_pool
                                        .iter()
                                        .filter(|l| !l.listing_id.is_empty())
                                        .map(|l| l.listing_id.clone())
                                        .collect();
                                    for l in &prev.listing_pool {
                                        if result.listing_pool.len() >= 60 {
                                            break;
                                        }
                                        if !l.listing_id.is_empty()
                                            && seen.insert(l.listing_id.clone())
                                        {
                                            result.listing_pool.push(l.clone());
                                        }
                                    }
                                    result.pool_matched = filter_listing_pool(
                                        &result.listing_pool,
                                        &result.filters,
                                        self.instant_buyout_only && !result.used_offline_fallback,
                                    )
                                    .len()
                                    .max(result.listings.len());
                                }
                            }
                        }
                        self.loading = false;
                        self.active_price_task = None;
                        self.local_filter_dirty = false;
                        self.editable_filters = result.filters.clone();
                        self.divine_in_ex = result.divine_in_ex.or(self.divine_in_ex);
                        self.apply_result_to_session(&result.item.raw_text, &result, false);
                        self.current_result = Some(result);
                    } else {
                        self.apply_result_to_session(&result.item.raw_text, &result, false);
                    }
                }
                AppEvent::SessionQueued {
                    id,
                    item,
                    raw_text,
                    instant,
                } => {
                    if !self.session_items.iter().any(|e| e.raw_text == raw_text) {
                        self.session_items.push(SessionEntry {
                            id,
                            item: *item,
                            status: if instant.source == PriceSource::Ninja {
                                SessionItemStatus::Done
                            } else {
                                SessionItemStatus::Pricing
                            },
                            list_price_ex: (instant.estimate.list_price_ex > 0.0)
                                .then_some(instant.estimate.list_price_ex),
                            quick_sell_ex: (instant.estimate.quick_sell_ex > 0.0)
                                .then_some(instant.estimate.quick_sell_ex),
                            confidence: instant.estimate.confidence,
                            recommendation: instant.recommendation.clone(),
                            source: Some(instant.source),
                            icon_url: None,
                            raw_text,
                            last_result: Some(*instant),
                        });
                    }
                }
                AppEvent::SessionPriced { id, result } => {
                    self.obs_count = self.current_engine().observation_count();
                    self.divine_in_ex = result.divine_in_ex.or(self.divine_in_ex);
                    let icon_url = result
                        .listings
                        .first()
                        .and_then(|l| l.item_summary.icon.clone());
                    if let Some(entry) = self.session_items.iter_mut().find(|e| e.id == id) {
                        entry.status = if let Some(err) = &result.error {
                            SessionItemStatus::Error(err.clone())
                        } else {
                            SessionItemStatus::Done
                        };
                        entry.list_price_ex = (result.estimate.list_price_ex > 0.0)
                            .then_some(result.estimate.list_price_ex);
                        entry.quick_sell_ex = (result.estimate.quick_sell_ex > 0.0)
                            .then_some(result.estimate.quick_sell_ex);
                        entry.confidence = result.estimate.confidence;
                        entry.recommendation = result.recommendation.clone();
                        entry.source = Some(result.source);
                        if icon_url.is_some() {
                            entry.icon_url = icon_url;
                        }
                        entry.last_result = Some(*result);
                    }
                }
                AppEvent::MarketRefreshed {
                    stats_count,
                    divine_in_ex,
                    chaos_in_ex,
                    ninja_count,
                    leagues,
                    error,
                } => {
                    self.market_refreshing = false;
                    self.stats_count = stats_count;
                    self.ninja_count = ninja_count;
                    if divine_in_ex.is_some() {
                        self.divine_in_ex = divine_in_ex;
                    }
                    if chaos_in_ex.is_some() {
                        self.chaos_in_ex = chaos_in_ex;
                    }
                    self.ninja_last_update =
                        chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
                    if !leagues.is_empty() {
                        let cur_missing = !leagues.iter().any(|l| l == &self.config.league);
                        if cur_missing {
                            let picked = leagues
                                .iter()
                                .find(|l| {
                                    let low = l.to_ascii_lowercase();
                                    !low.contains("ssf") && !low.contains("ruthless")
                                })
                                .unwrap_or(&leagues[0])
                                .clone();
                            self.config.league = picked.clone();
                            let _ = self.config.save();
                            self.set_toast(format!("Switched league to {}", picked), 4);
                        }
                        self.available_leagues = leagues;
                    }
                    self.settings_msg = match error {
                        Some(e) => Some(format!("Refresh warning: {}", e)),
                        None => Some(format!(
                            "Updated {} stats · {} poe.ninja items",
                            stats_count, ninja_count
                        )),
                    };
                    win::trim_working_set();
                }
                AppEvent::TrendsSynced {
                    added,
                    total,
                    error,
                } => {
                    self.trends_syncing = false;
                    self.obs_count = total;
                    self.settings_msg = match error {
                        Some(e) => Some(format!("Trend sync error: {}", e)),
                        None => Some(format!("Synced +{} listings ({} total)", added, total)),
                    };
                }
                AppEvent::ObsCountUpdated(total) => {
                    self.obs_count = total;
                }
                AppEvent::LoginFinished { attempt, result } => {
                    if attempt != self.login_attempt || self.login_task.take().is_none() {
                        continue;
                    }
                    match result.and_then(|sid| self.save_session(&sid)) {
                        Ok(()) => {
                            self.manual_session.clear();
                            self.settings_msg = Some("Signed in to Path of Exile.".to_string());
                            self.set_toast("Signed in to Path of Exile", 4);
                        }
                        Err(err) => {
                            self.settings_msg = Some(format!("Login failed: {err}"));
                            self.set_toast(format!("Login failed: {err}"), 5);
                        }
                    }
                }
                AppEvent::FracturedFloorResult { seq, estimate } => {
                    if seq == self.current_seq {
                        self.loading = false;
                        if let (Some(cur), Some(frac_floor)) =
                            (self.current_result.as_mut(), estimate)
                        {
                            let div = cur.divine_in_ex;
                            if frac_floor.list_price_ex > cur.estimate.list_price_ex * 1.15 {
                                let old_p = format_price(cur.estimate.list_price_ex, div);
                                let new_p = format_price(frac_floor.list_price_ex, div);
                                cur.estimate.quick_sell_ex = frac_floor.quick_sell_ex;
                                cur.estimate.fair_low_ex = frac_floor.fair_low_ex;
                                cur.estimate.list_price_ex = frac_floor.list_price_ex;
                                cur.estimate.high_ex = frac_floor.high_ex;
                                cur.estimate.notes.insert(
                                    0,
                                    format!(
                                        "Fractured base ({}) exceeds wearable comps ({})",
                                        new_p, old_p
                                    ),
                                );
                            } else {
                                cur.estimate.notes.push(format!(
                                    "Fractured base floor: ~{}",
                                    format_price(frac_floor.list_price_ex, div)
                                ));
                            }
                        } else {
                            self.set_toast("No fractured base comps found", 3);
                        }
                    }
                }
                AppEvent::FloorBracketResult {
                    seq,
                    bracket,
                    error,
                } => {
                    if seq == self.current_seq {
                        self.loading = false;
                        self.active_price_task = None;
                        if let Some(err) = error {
                            self.set_toast(err, 4);
                        } else if let (Some(cur), Some(fb)) =
                            (self.current_result.as_mut(), bracket)
                        {
                            cur.floor_bracket = Some(fb);
                        } else {
                            self.set_toast("No subset floor with >= 2 comps found", 3);
                        }
                    }
                }
                AppEvent::FocusTab(tab_opt) => {
                    if let Some(t) = tab_opt {
                        self.active_tab = t;
                    }
                }
                AppEvent::ClearSession => {
                    self.session_items.clear();
                    self.last_export_msg = None;
                }
                AppEvent::Toast(msg) => {
                    self.set_toast(msg, 3);
                }
                AppEvent::Quit => {
                    tray::remove_tray_icon();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn hide_window(&mut self, restore_game_focus: bool) {
        let hwnd_val = win::ensure_hwnd(&self.hwnd);
        let target = if restore_game_focus {
            self.last_game_hwnd
        } else {
            None
        };
        self.selected_listing_idx = None;
        self.expanded_for_compare = false;
        self.active_resize = None;
        win::set_resizing(false);
        win::hide_overlay(hwnd_val, target);
        self.was_focused = false;
    }

    fn sync_compare_window_width(&mut self, ctx: &egui::Context, want_compare: bool) {
        if self.active_resize.is_some() {
            return;
        }
        let hwnd = win::ensure_hwnd(&self.hwnd);
        if hwnd == 0 || !win::is_window_visible(hwnd) {
            return;
        }
        let Some((l, t, r, b)) = win::window_rect(hwnd) else {
            return;
        };
        let cur_w = r - l;
        let cur_h = (b - t).max(380);
        let dpi = win::window_dpi_scale(hwnd);
        let base_min_px = (self.config.overlay_width * dpi).round() as i32;
        let extra_px = (self.config.compare_width * ctx.pixels_per_point()).round() as i32;
        if want_compare {
            if !self.expanded_for_compare {
                self.pre_compare_width = cur_w.max(base_min_px);
                self.expanded_for_compare = true;
            }
            let target_w = self.pre_compare_width + extra_px;
            if (cur_w - target_w).abs() > 4 {
                win::resize_overlay_keep_pos(hwnd, target_w, cur_h);
                self.last_saved_win_px = (target_w, cur_h);
                ctx.request_repaint();
            }
        } else if self.expanded_for_compare {
            self.expanded_for_compare = false;
            let target_w = self.pre_compare_width.max(base_min_px);
            if (cur_w - target_w).abs() > 4 {
                win::resize_overlay_keep_pos(hwnd, target_w, cur_h);
            }
            self.last_saved_win_px = (target_w, cur_h);
            ctx.request_repaint();
        }
    }

    fn handle_borderless_window_resize(&mut self, ctx: &egui::Context) {
        let hwnd = win::ensure_hwnd(&self.hwnd);
        if hwnd == 0 || !win::is_window_visible(hwnd) {
            if self.active_resize.is_some() {
                self.active_resize = None;
                win::set_resizing(false);
            }
            return;
        }

        let icon_for = |re: win::ResizeEdge| match re {
            win::ResizeEdge::Left | win::ResizeEdge::Right => egui::CursorIcon::ResizeHorizontal,
            win::ResizeEdge::Top | win::ResizeEdge::Bottom => egui::CursorIcon::ResizeVertical,
            win::ResizeEdge::TopLeft | win::ResizeEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
            win::ResizeEdge::TopRight | win::ResizeEdge::BottomLeft => egui::CursorIcon::ResizeNeSw,
        };

        if let Some(ar) = self.active_resize {
            ctx.set_cursor_icon(icon_for(ar.edge));
            let dpi = win::window_dpi_scale(hwnd);
            let cmp_px = if self.expanded_for_compare {
                (self.config.compare_width * ctx.pixels_per_point()).round() as i32
            } else {
                0
            };
            let min_w = (480.0 * dpi).round() as i32 + cmp_px;
            let min_h = (380.0 * dpi).round() as i32;

            if win::primary_mouse_down() {
                let cur = win::cursor_pos();
                let dx = cur.0 - ar.start_cursor.0;
                let dy = cur.1 - ar.start_cursor.1;
                let (nx, ny, nw, nh) = win::compute_resized_rect(
                    ar.edge,
                    ar.start_rect,
                    dx,
                    dy,
                    min_w,
                    min_h,
                    ar.work,
                );
                if let Some((cl, ct, cr, cb)) = win::window_rect(hwnd) {
                    if (nx, ny, nw, nh) != (cl, ct, cr - cl, cb - ct) {
                        win::set_window_rect(hwnd, nx, ny, nw, nh);
                        self.last_saved_win_px = (nw, nh);
                        if self.expanded_for_compare {
                            self.pre_compare_width =
                                (nw - cmp_px).max((480.0 * dpi).round() as i32);
                        }
                    }
                }
                ctx.request_repaint();
            } else {
                self.active_resize = None;
                win::set_resizing(false);
                if let Some((cl, ct, cr, cb)) = win::window_rect(hwnd) {
                    let (pw, ph) = (cr - cl, cb - ct);
                    let lw = (((pw - cmp_px) as f32) / dpi).round().clamp(480.0, 2000.0);
                    let lh = ((ph as f32) / dpi).round().clamp(380.0, 1400.0);
                    self.config.overlay_width = lw;
                    self.config.overlay_height = lh;
                    win::set_overlay_size_logical(lw as i32, lh as i32);
                    self.last_saved_win_px = (pw, ph);
                    let _ = self.config.save();
                }
            }
            return;
        }

        let rect = ctx.content_rect();
        let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
            return;
        };
        let edge = 6.0_f32;
        let corner = 14.0_f32;
        let on_left = pos.x <= rect.left() + edge;
        let on_right = pos.x >= rect.right() - edge;
        let on_top_zone = pos.y <= rect.top() + edge
            && !(pos.x >= rect.right() - 62.0 && pos.x <= rect.right() - 10.0);
        let on_bottom = pos.y >= rect.bottom() - edge;

        let near_left = pos.x <= rect.left() + corner;
        let near_right = pos.x >= rect.right() - corner;
        let near_top = pos.y <= rect.top() + corner
            && !(pos.x >= rect.right() - 62.0 && pos.x <= rect.right() - 10.0);
        let near_bottom = pos.y >= rect.bottom() - corner;

        let resize_edge = if (on_left && near_top) || (on_top_zone && near_left) {
            Some(win::ResizeEdge::TopLeft)
        } else if (on_right && near_top) || (on_top_zone && near_right) {
            Some(win::ResizeEdge::TopRight)
        } else if (on_left && near_bottom) || (on_bottom && near_left) {
            Some(win::ResizeEdge::BottomLeft)
        } else if (on_right && near_bottom) || (on_bottom && near_right) {
            Some(win::ResizeEdge::BottomRight)
        } else if on_left {
            Some(win::ResizeEdge::Left)
        } else if on_right {
            Some(win::ResizeEdge::Right)
        } else if on_top_zone {
            Some(win::ResizeEdge::Top)
        } else if on_bottom {
            Some(win::ResizeEdge::Bottom)
        } else {
            None
        };

        if let Some(re) = resize_edge {
            if !ctx.is_using_pointer() {
                ctx.set_cursor_icon(icon_for(re));
                if ctx.input(|i| i.pointer.primary_pressed()) {
                    if let Some(start_rect) = win::window_rect(hwnd) {
                        let start_cursor = win::cursor_pos();
                        let work =
                            win::monitor_work_area_for_point(start_rect.0 + 8, start_rect.1 + 8);
                        self.active_resize = Some(ActiveWindowResize {
                            edge: re,
                            start_cursor,
                            start_rect,
                            work,
                        });
                        win::set_resizing(true);
                        ctx.request_repaint();
                    }
                }
            }
        }
    }

    fn sync_user_window_resize(&mut self, ctx: &egui::Context) {
        let hwnd = win::ensure_hwnd(&self.hwnd);
        if hwnd == 0
            || !win::is_window_visible(hwnd)
            || self.expanded_for_compare
            || self.active_resize.is_some()
        {
            return;
        }
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let Some((l, t, r, b)) = win::window_rect(hwnd) else {
            return;
        };
        let (cur_w, cur_h) = (r - l, b - t);
        if cur_w <= 0 || cur_h <= 0 {
            return;
        }
        if self.last_saved_win_px != (0, 0) && (cur_w, cur_h) != self.last_saved_win_px {
            let dpi = win::window_dpi_scale(hwnd);
            let lw = (cur_w as f32 / dpi).round().clamp(480.0, 2000.0);
            let lh = (cur_h as f32 / dpi).round().clamp(380.0, 1400.0);
            if (lw - self.config.overlay_width).abs() >= 4.0
                || (lh - self.config.overlay_height).abs() >= 4.0
            {
                self.config.overlay_width = lw;
                self.config.overlay_height = lh;
                win::set_overlay_size_logical(lw as i32, lh as i32);
                let _ = self.config.save();
            }
        }
        self.last_saved_win_px = (cur_w, cur_h);
    }

    fn render_compare_sidebar(
        &mut self,
        ctx: &egui::Context,
        user: &ParsedItem,
        listing: &poe2_price_core::Listing,
        divine_in_ex: Option<f64>,
    ) {
        let live_icon_url = self
            .current_result
            .as_ref()
            .and_then(|r| r.listings.first())
            .and_then(|l| l.item_summary.icon.clone());
        let user_tex = self.resolve_item_icon(user, live_icon_url.as_deref(), ctx);
        let listing_tex = self.resolve_named_icon(
            &listing.item_summary.type_line,
            listing.item_summary.icon.as_deref(),
            false,
            ctx,
        );
        let mut close_clicked = false;

        let cmp_resp = egui::SidePanel::right(format!("compare_sidebar_{}", self.layout_gen))
            .default_width(self.config.compare_width.clamp(340.0, 720.0))
            .width_range(340.0..=720.0)
            .resizable(true)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
                    .inner_margin(Margin::same(8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("COMPARE")
                                .size(11.0)
                                .strong()
                                .color(theme::GOLD),
                        )
                        .selectable(false),
                    );
                    ui.label(
                        RichText::new(truncate_str(&listing.account, 18))
                            .size(theme::FONT_XS)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if draw_close_button(ui)
                            .on_hover_text("Close compare panel")
                            .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });
                theme::gothic_divider(ui);
                let cmp_w = (ui.available_width() - 6.0).max(200.0);
                egui::ScrollArea::vertical()
                    .id_salt("compare_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(cmp_w);
                        ui.set_max_width(cmp_w);
                        render_compare_columns(
                            ui,
                            user,
                            user_tex,
                            listing,
                            listing_tex,
                            divine_in_ex,
                        );
                    });
            });

        let new_cmp_w = cmp_resp.response.rect.width().round().clamp(340.0, 720.0);
        if !ctx.input(|i| i.pointer.any_down())
            && (new_cmp_w - self.config.compare_width).abs() >= 2.0
        {
            self.config.compare_width = new_cmp_w;
            let _ = self.config.save();
        }
        if close_clicked {
            self.selected_listing_idx = None;
        }
    }

    fn export_session_csv(&mut self) {
        let dir = app_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let ts = chrono::Local::now().format("%Y%m%d_%H%M");
        let path = dir.join(format!("session_{}.csv", ts));
        match std::fs::File::create(&path) {
            Ok(mut f) => {
                let _ = writeln!(
                    f,
                    "Name,Base Type,Rarity,Item Level,Quick Sell (ex),List Price (ex),Confidence,Recommendation,Source"
                );
                for e in &self.session_items {
                    let name = csv_escape(e.item.display_name().as_str());
                    let base = csv_escape(&e.item.base_type);
                    let rec = csv_escape(&e.recommendation);
                    let src = e.source.map(|s| s.label()).unwrap_or("");
                    let _ = writeln!(
                        f,
                        "{},{},{:?},{},{:.2},{:.2},{},{},{}",
                        name,
                        base,
                        e.item.rarity,
                        e.item.ilvl.unwrap_or(0),
                        e.quick_sell_ex.unwrap_or(0.0),
                        e.list_price_ex.unwrap_or(0.0),
                        e.confidence.label(),
                        rec,
                        src
                    );
                }
                self.last_export_msg = Some(format!("Saved: {}", path.display()));
            }
            Err(err) => {
                self.last_export_msg = Some(format!("Export failed: {}", err));
            }
        }
    }

    fn rebuild_engine_with_config(&mut self) {
        let old = self.current_engine();
        let stats = old.stats.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ninja = old.ninja.read().unwrap_or_else(|e| e.into_inner()).clone();
        let knn = old.knn.read().unwrap_or_else(|e| e.into_inner()).clone();
        let cache_dir = app_data_dir().join("cache");
        self.restore_clipboard
            .store(self.config.restore_clipboard, Ordering::Relaxed);
        self.background_harvest
            .store(self.config.background_harvest, Ordering::Relaxed);
        self.hide_on_focus_loss
            .store(self.config.hide_on_focus_loss, Ordering::Relaxed);
        let new_engine = Arc::new(PriceEngine::new(
            self.trade.clone(),
            stats,
            ninja,
            knn,
            self.config.league.clone(),
            self.config.search_config(),
            self.config.thresholds(),
            self.config.max_listings,
            cache_dir,
        ));
        *self.engine_slot.write().unwrap_or_else(|e| e.into_inner()) = new_engine;
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, exalt_icon: Option<egui::TextureId>) {
        let hwnd = win::ensure_hwnd(&self.hwnd);
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
                    .inner_margin(Margin::symmetric(10, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    icons::draw_inline_icon(ui, exalt_icon, 18.0);
                    let drag_resp = ui
                        .add(
                            egui::Label::new(
                                RichText::new("PoE2 Price")
                                    .size(13.5)
                                    .strong()
                                    .color(theme::GOLD),
                            )
                            .selectable(false)
                            .sense(egui::Sense::drag()),
                        )
                        .on_hover_cursor(egui::CursorIcon::Grab);
                    if drag_resp.drag_started() {
                        win::start_window_drag(hwnd);
                    }

                    ui.add_space(4.0);
                    theme::pill_track_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if theme::segmented_btn(ui, "Item", self.active_tab == Tab::Item)
                                .clicked()
                            {
                                self.active_tab = Tab::Item;
                            }
                            let sess_lbl = format!("Session ({})", self.session_items.len());
                            if theme::segmented_btn(
                                ui,
                                &sess_lbl,
                                self.active_tab == Tab::Session,
                            )
                            .clicked()
                            {
                                self.active_tab = Tab::Session;
                            }
                            if theme::segmented_btn(
                                ui,
                                "Settings",
                                self.active_tab == Tab::Settings,
                            )
                            .clicked()
                            {
                                self.active_tab = Tab::Settings;
                            }
                        });
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        if draw_close_button(ui)
                            .on_hover_text("Hide to tray (Esc)")
                            .clicked()
                        {
                            self.hide_window(true);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("—").size(12.0).color(theme::TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .on_hover_text("Minimize to tray")
                            .clicked()
                        {
                            self.hide_window(true);
                        }
                        if self.active_tab == Tab::Item {
                            ui.add_space(4.0);
                            if theme::segmented_btn(
                                ui,
                                if self.pinned { "Pinned" } else { "Pin" },
                                self.pinned,
                            )
                            .on_hover_text("Keep overlay open when clicking outside")
                            .clicked()
                            {
                                self.pinned = !self.pinned;
                            }
                            ui.add_space(2.0);
                            if theme::segmented_btn(
                                ui,
                                "History",
                                self.config.show_history_panel,
                            )
                            .on_hover_text("Show/hide History sidebar")
                            .clicked()
                            {
                                self.config.show_history_panel = !self.config.show_history_panel;
                                let _ = self.config.save();
                            }
                        }
                        if let Some(div_ex) = self.divine_in_ex {
                            if div_ex >= 5.0 {
                                ui.add_space(4.0);
                                let mut cheat = format!("1 Divine = {:.0} Exalted", div_ex);
                                if let Some(cx) = self.chaos_in_ex.filter(|&c| c > 0.0) {
                                    cheat.push_str(&format!(" ({:.1} Chaos)", div_ex / cx));
                                }
                                cheat.push('\n');
                                for step in 1..=9 {
                                    let f = step as f64 / 10.0;
                                    let ex = div_ex * f;
                                    if let Some(cx) = self.chaos_in_ex.filter(|&c| c > 0.0) {
                                        cheat.push_str(&format!(
                                            "\n{:.1} div = {:.0} ex  ({:.1} c)",
                                            f,
                                            ex,
                                            ex / cx
                                        ));
                                    } else {
                                        cheat.push_str(&format!("\n{:.1} div = {:.0} ex", f, ex));
                                    }
                                }
                                ui.horizontal(|ui| {
                                    theme::meta_pill(
                                        ui,
                                        &format!("1d={:.0}e", div_ex),
                                        theme::GOLD,
                                    );
                                })
                                .response
                                .on_hover_text(cheat);
                            }
                        }
                        ui.add_space(4.0);
                        if self.login_task.is_some() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new("Signing in…")
                                        .size(theme::FONT_SM)
                                        .color(theme::GOLD),
                                )
                                .selectable(false),
                            );
                            ui.spinner();
                        } else if self.config.session().is_none() {
                            if ui
                                .add(theme::primary_btn("GGG Login"))
                                .on_hover_text(
                                    "Sign in to Path of Exile for higher account rate limits",
                                )
                                .clicked()
                            {
                                self.start_ggg_login(ctx.clone());
                            }
                        } else {
                            let resp = egui::Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(64, 132, 88, 28))
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    Color32::from_rgba_unmultiplied(122, 194, 146, 95),
                                ))
                                .corner_radius(CornerRadius::same(2))
                                .inner_margin(Margin::symmetric(7, 3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(7.0, 7.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().circle_filled(
                                            dot_rect.center(),
                                            3.0,
                                            theme::STATUS_GOOD,
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new("PoE")
                                                    .size(theme::FONT_SM)
                                                    .strong()
                                                    .color(Color32::from_rgba_unmultiplied(
                                                        142, 208, 162, 235,
                                                    )),
                                            )
                                            .selectable(false),
                                        );
                                    });
                                })
                                .response
                                .interact(egui::Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(
                                    "Signed in to Path of Exile (account rate limits active) — click to manage",
                                );
                            if resp.clicked() {
                                self.active_tab = Tab::Settings;
                            }
                        }
                        let rem_w = ui.available_width();
                        if rem_w > 8.0 {
                            let bar_drag = ui
                                .allocate_response(
                                    egui::vec2(rem_w, 22.0),
                                    egui::Sense::drag(),
                                )
                                .on_hover_cursor(egui::CursorIcon::Grab);
                            if bar_drag.drag_started() {
                                win::start_window_drag(hwnd);
                            }
                        }
                    });
                });
            });
    }

    fn render_history_sidebar(&mut self, ctx: &egui::Context) {
        let order: Vec<usize> = (0..self.session_items.len()).rev().collect();
        let snapshots: Vec<(ParsedItem, Option<String>)> = order
            .iter()
            .map(|&idx| {
                let e = &self.session_items[idx];
                (e.item.clone(), e.icon_url.clone())
            })
            .collect();
        let mut row_icons: Vec<Option<egui::TextureId>> = Vec::with_capacity(order.len());
        for (it, url) in &snapshots {
            row_icons.push(self.resolve_item_icon(it, url.as_deref(), ctx));
        }

        let active_raw = self.current_item.as_ref().map(|it| it.raw_text.clone());
        let divine_in_ex = self.divine_in_ex;
        let mut select_idx: Option<usize> = None;
        let mut remove_idx: Option<usize> = None;
        let mut clear_all = false;

        let hist_resp = egui::SidePanel::right(format!("history_sidebar_{}", self.layout_gen))
            .default_width(self.config.history_width.clamp(140.0, 400.0))
            .width_range(140.0..=400.0)
            .resizable(true)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
                    .inner_margin(Margin::same(8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("HISTORY")
                                .size(11.0)
                                .strong()
                                .color(theme::GOLD),
                        )
                        .selectable(false),
                    );
                    ui.label(
                        RichText::new(format!("({})", self.session_items.len()))
                            .size(11.0)
                            .color(theme::TEXT_MUTED),
                    );
                    if !self.session_items.is_empty() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Clear")
                                            .size(10.5)
                                            .color(theme::TEXT_MUTED),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE),
                                )
                                .clicked()
                            {
                                clear_all = true;
                            }
                        });
                    }
                });
                theme::gothic_divider(ui);

                if let Some(result) = self.current_result.as_ref() {
                    if let Some(comparison) = result.ask_comparison.as_ref() {
                        let now = chrono::Utc::now();
                        if !comparison.is_current_at(now) {
                            ui.label("The saved asking-price check expired.");
                        } else {
                            let minutes = (comparison.later_at - comparison.earlier_at).num_minutes();
                            let elapsed = if minutes < 60 {
                                format!("{minutes}m")
                            } else {
                                format!("{:.1}h", minutes as f64 / 60.0)
                            };
                            let title = if comparison.is_new
                                && now - comparison.later_at < chrono::Duration::minutes(1)
                            {
                                "New asking-price check"
                            } else {
                                "Saved asking-price check"
                            };
                            ui.label(RichText::new(title).strong().color(theme::GOLD));
                            ui.label(format!(
                                "{:.2} ex estimate (n={}) → {:.2} ex median ask ({} sellers)",
                                comparison.earlier_estimate_ex, comparison.earlier_samples,
                                comparison.later_median_ask_ex, comparison.later_sellers,
                            ));
                            ui.label(format!("{:+.1}% over {elapsed}", comparison.change_pct()));
                            ui.label(
                                RichText::new(format!("Sampled {}", comparison.later_at.format("%Y-%m-%d %H:%M UTC")))
                                    .size(theme::FONT_SM).color(theme::TEXT_MUTED)
                            );
                        }
                        theme::gothic_divider(ui);
                    } else if result.source == PriceSource::Trade && result.error.is_none() {
                        ui.label(
                            RichText::new(format!(
                                "Asking-price check needs two fresh equivalent searches, {}m to {}d apart, with at least {} sellers each.",
                                VALIDATION_MIN_MINUTES, VALIDATION_WINDOW_HOURS / 24, VALIDATION_MIN_SELLERS,
                            )).size(theme::FONT_SM).color(theme::TEXT_MUTED)
                        );
                        theme::gothic_divider(ui);
                    }
                }

                egui::ScrollArea::vertical()
                    .id_salt("history_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if order.is_empty() {
                            theme::card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("Checked items appear here.\nPress Alt+E on any item.")
                                        .size(theme::FONT_SM)
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                            return;
                        }

                        for (pos, idx) in order.into_iter().enumerate() {
                            let e = &self.session_items[idx];
                            let is_active = active_raw
                                .as_deref()
                                .map(|r| r == e.raw_text)
                                .unwrap_or(false);
                            let r_col = theme::rarity_color(e.item.rarity);
                            let tex = row_icons[pos];
                            let (bg, border) = if is_active {
                                (theme::BG_ELEVATED, theme::GOLD_DIM)
                            } else {
                                (theme::BG_DARK, theme::BORDER)
                            };

                            egui::Frame::new()
                                .fill(bg)
                                .stroke(Stroke::new(1.0_f32, border))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(6, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let left_w = (ui.available_width() - 20.0).max(60.0);
                                        let resp = ui
                                            .allocate_ui_with_layout(
                                                egui::vec2(left_w, 0.0),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    icons::draw_item_icon(
                                                        ui,
                                                        tex,
                                                        28.0,
                                                        r_col.gamma_multiply(0.45),
                                                        &e.item.base_type,
                                                    );
                                                    ui.vertical(|ui| {
                                                        ui.spacing_mut().item_spacing.y = 1.0;
                                                        ui.label(
                                                            RichText::new(truncate_str(
                                                                &e.item.display_name(),
                                                                18,
                                                            ))
                                                            .size(11.5)
                                                            .strong()
                                                            .color(r_col),
                                                        );
                                                        match &e.status {
                                                            SessionItemStatus::Done => {
                                                                if let Some(v) = e.list_price_ex {
                                                                    ui.horizontal(|ui| {
                                                                        ui.spacing_mut()
                                                                            .item_spacing
                                                                            .x = 2.0;
                                                                        ui.label(
                                                                            RichText::new("List ")
                                                                                .size(10.5)
                                                                                .color(
                                                                                    theme::TEXT_MUTED,
                                                                                ),
                                                                        );
                                                                        let h_tip = format_price_tooltip(
                                                                            v,
                                                                            divine_in_ex,
                                                                            self.chaos_in_ex,
                                                                        );
                                                                        let lbl = ui.label(
                                                                            RichText::new(
                                                                                format_price_short_market(
                                                                                    v,
                                                                                    divine_in_ex,
                                                                                    self.chaos_in_ex,
                                                                                ),
                                                                            )
                                                                            .size(11.5)
                                                                            .strong()
                                                                            .color(theme::GOLD),
                                                                        );
                                                                        if !h_tip.is_empty() {
                                                                            lbl.on_hover_text(h_tip);
                                                                        }
                                                                    });
                                                                } else {
                                                                    ui.label(
                                                                        RichText::new("No matches")
                                                                            .size(10.5)
                                                                            .color(
                                                                                theme::TEXT_MUTED,
                                                                            ),
                                                                    );
                                                                }
                                                            }
                                                            SessionItemStatus::Pricing => {
                                                                if let Some(v) = e.list_price_ex {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "~{} …",
                                                                            format_price_short_market(
                                                                                v,
                                                                                divine_in_ex,
                                                                                self.chaos_in_ex
                                                                            )
                                                                        ))
                                                                        .size(10.5)
                                                                        .color(
                                                                            theme::TEXT_SECONDARY,
                                                                        ),
                                                                    );
                                                                } else {
                                                                    ui.label(
                                                                        RichText::new("Checking...")
                                                                            .size(10.5)
                                                                            .color(
                                                                                theme::TEXT_MUTED,
                                                                            ),
                                                                    );
                                                                }
                                                            }
                                                            SessionItemStatus::Pending => {
                                                                ui.label(
                                                                    RichText::new("Queued...")
                                                                        .size(10.5)
                                                                        .color(theme::TEXT_MUTED),
                                                                );
                                                            }
                                                            SessionItemStatus::Error(_) => {
                                                                ui.label(
                                                                    RichText::new("Error")
                                                                        .size(10.5)
                                                                        .color(theme::STATUS_BAD),
                                                                );
                                                            }
                                                        }
                                                    });
                                                },
                                            )
                                            .response
                                            .interact(egui::Sense::click())
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if resp.clicked() {
                                            select_idx = Some(idx);
                                        }

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .add(
                                                        egui::Button::new(
                                                            RichText::new("×")
                                                                .size(12.0)
                                                                .color(theme::TEXT_MUTED),
                                                        )
                                                        .fill(Color32::TRANSPARENT)
                                                        .stroke(Stroke::NONE),
                                                    )
                                                    .on_hover_text("Remove")
                                                    .clicked()
                                                {
                                                    remove_idx = Some(idx);
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(4.0);
                        }
                    });
            });

        let new_hist_w = hist_resp.response.rect.width().round().clamp(140.0, 400.0);
        if !ctx.input(|i| i.pointer.any_down())
            && (new_hist_w - self.config.history_width).abs() >= 2.0
        {
            self.config.history_width = new_hist_w;
            let _ = self.config.save();
        }

        if clear_all {
            self.session_items.clear();
            self.last_export_msg = None;
        } else if let Some(idx) = remove_idx {
            self.session_items.remove(idx);
        } else if let Some(idx) = select_idx {
            if let Some(entry) = self.session_items.get(idx).cloned() {
                if let Some(res) = entry.last_result {
                    if res.query_json.is_some()
                        && !res.matches_listing_currency(self.config.trade_currency)
                    {
                        self.start_price_check(
                            entry.item,
                            res.mode,
                            Some(res.filters),
                            ctx,
                            false,
                            false,
                        );
                        return;
                    }
                    self.current_seq += 1;
                    self.loading = false;
                    self.local_filter_dirty = false;
                    self.current_item = Some(entry.item);
                    self.current_mode = res.mode;
                    self.selected_listing_idx = None;
                    self.editable_filters = res.filters.clone();
                    self.current_result = Some(res);
                    self.paste_error = None;
                } else {
                    self.start_price_check(
                        entry.item,
                        SearchMode::Standard,
                        None,
                        ctx,
                        false,
                        false,
                    );
                }
            }
        }
    }

    fn render_item_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        exalt_icon: Option<egui::TextureId>,
        chaos_icon: Option<egui::TextureId>,
        divine_icon: Option<egui::TextureId>,
    ) {
        let item_opt = self.current_item.clone();
        let res_opt = self.current_result.clone();
        let live_icon_url = res_opt
            .as_ref()
            .and_then(|r| r.listings.first())
            .and_then(|l| l.item_summary.icon.clone());
        let item_tex = item_opt
            .as_ref()
            .and_then(|it| self.resolve_item_icon(it, live_icon_url.as_deref(), ctx));

        let content_w = (ui.available_width() - 12.0).max(240.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(content_w);
                ui.set_max_width(content_w);
                {
                    let (s_st, f_st) = self.current_engine().rate_limit_status();
                    let hard_secs = match (s_st, f_st) {
                        (
                            RateLimitStatus::RateLimited { retry_after_secs: a },
                            RateLimitStatus::RateLimited { retry_after_secs: b },
                        ) => Some(a.max(b)),
                        (RateLimitStatus::RateLimited { retry_after_secs }, _)
                        | (_, RateLimitStatus::RateLimited { retry_after_secs }) => {
                            Some(retry_after_secs)
                        }
                        _ => None,
                    };
                    let soft_secs = match (s_st, f_st) {
                        (
                            RateLimitStatus::Throttled { wait_secs: a },
                            RateLimitStatus::Throttled { wait_secs: b },
                        ) => Some(a.max(b)),
                        (RateLimitStatus::Throttled { wait_secs }, _)
                        | (_, RateLimitStatus::Throttled { wait_secs }) => Some(wait_secs),
                        _ => None,
                    };
                    if let Some(secs) = hard_secs {
                        ctx.request_repaint_after(Duration::from_secs(1));
                        theme::gothic_card(ui, theme::STATUS_BAD, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "GGG Rate Limit active — wait {}s (pause searches so timer doesn't reset)",
                                    secs
                                ))
                                .color(theme::STATUS_BAD)
                                .strong(),
                            );
                        });
                        ui.add_space(6.0);
                    } else if let Some(secs) = soft_secs {
                        ctx.request_repaint_after(Duration::from_secs(1));
                        theme::gothic_card(ui, theme::STATUS_WARN, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!(
                                    "Pacing Trade API — next slot in {}s",
                                    secs
                                ))
                                .color(theme::STATUS_WARN)
                                .strong(),
                            );
                        });
                        ui.add_space(6.0);
                    }
                }

                if let Some(item) = item_opt {
                    let r_col = theme::rarity_color(item.rarity);
                    let has_equip_rows = self.editable_filters.iter().any(|r| r.kind == "equip");
                    let equip_active = self
                        .editable_filters
                        .iter()
                        .any(|r| r.kind == "equip" && r.enabled);
                    let mut equip_pill_toggled = false;
                    // Item header card with real game icon slot.
                    theme::gothic_card(ui, r_col.gamma_multiply(0.85), |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            icons::draw_item_icon(
                                ui,
                                item_tex,
                                56.0,
                                r_col.gamma_multiply(0.55),
                                &item.base_type,
                            );
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                let has_listings = res_opt
                                    .as_ref()
                                    .is_some_and(|r| !r.listings.is_empty());
                                let title = item.display_name();
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if has_listings {
                                        let is_open = self.selected_listing_idx.is_some();
                                        if draw_eye_button(ui, is_open)
                                            .on_hover_text("Toggle side-by-side market compare")
                                            .clicked()
                                        {
                                            self.selected_listing_idx = if is_open {
                                                None
                                            } else {
                                                Some(0)
                                            };
                                        }
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&title)
                                                .size(15.5)
                                                .strong()
                                                .color(r_col),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&title);
                                });
                                ui.label(
                                    RichText::new(&item.item_class)
                                        .size(theme::FONT_SM)
                                        .color(theme::TEXT_SECONDARY),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    if let Some(ilvl) = item.ilvl {
                                        theme::meta_pill(
                                            ui,
                                            &format!("iLvl {}", ilvl),
                                            theme::TEXT_SECONDARY,
                                        );
                                    }
                                    if let Some(q) = item.quality {
                                        let q_lbl = match &item.catalyst_type {
                                            Some(cat) => format!("Q+{}% {}", q, cat),
                                            None => format!("Q+{}%", q),
                                        };
                                        theme::meta_pill(ui, &q_lbl, theme::TEXT_SECONDARY);
                                    }
                                    if let Some(wp) = &item.weapon_props {
                                        let caster_slot = matches!(
                                            item.item_class.trim().to_ascii_lowercase().as_str(),
                                            "wands" | "wand" | "sceptres" | "sceptre" | "staves" | "staff"
                                        );
                                        let unmod = item.is_unmodifiable();
                                        let q20_pdps = wp.q20_pdps(item.quality, unmod).unwrap_or(0.0);
                                        let edps = wp.edps().unwrap_or(0.0);
                                        let q20_dps = wp.q20_dps(item.quality, unmod).unwrap_or(0.0);
                                        if q20_dps >= 25.0 && (!caster_slot || q20_pdps >= 60.0) {
                                            let dps_lbl = if q20_pdps >= 0.70 * q20_dps {
                                                format!("pDPS {:.0}", q20_pdps)
                                            } else if edps >= 0.70 * q20_dps {
                                                format!("eDPS {:.0}", edps)
                                            } else {
                                                format!("DPS {:.0}", q20_dps)
                                            };
                                            let q_note = if !unmod && item.quality.unwrap_or(0) < 20 {
                                                format!(
                                                    " (normalized to 20% quality; raw pDPS {:.0})",
                                                    wp.pdps().unwrap_or(0.0)
                                                )
                                            } else {
                                                String::new()
                                            };
                                            let tip = format!(
                                                "Total DPS: {:.0}{}\nPhysical DPS: {:.0}\nElemental DPS: {:.0}\n{}",
                                                q20_dps,
                                                q_note,
                                                q20_pdps,
                                                edps,
                                                if has_equip_rows {
                                                    "Click to toggle filter on/off (Enter to re-search Trade2)"
                                                } else {
                                                    "(Auto-applied to Trade2 search)"
                                                }
                                            );
                                            if draw_equip_toggle_pill(ui, &dps_lbl, has_equip_rows, equip_active)
                                                .on_hover_text(tip)
                                                .clicked()
                                                && has_equip_rows
                                            {
                                                equip_pill_toggled = true;
                                            }
                                        }
                                    }
                                    if item.sanctified {
                                        theme::meta_pill(ui, "Sanctified", theme::GOLD);
                                    }
                                    if item.corrupted {
                                        theme::meta_pill(ui, "Corrupted", theme::STATUS_BAD);
                                    }
                                    if item.unidentified {
                                        let unid_lbl = match item.unidentified_tier {
                                            Some(t) => format!("Unidentified (Tier {})", t),
                                            None => "Unidentified".to_string(),
                                        };
                                        theme::meta_pill(ui, &unid_lbl, theme::STATUS_WARN);
                                    }
                                    if item.item_class.to_ascii_lowercase().contains("sceptre") {
                                        if let Some(q20_sp) = item.q20_spirit().filter(|&v| v >= 50.0) {
                                            let unmod = item.is_unmodifiable();
                                            let tip = if !unmod && item.quality.unwrap_or(0) < 20 {
                                                format!(
                                                    "Spirit: {:.0} (Q20; raw {:.0})",
                                                    q20_sp,
                                                    item.spirit.unwrap_or(0.0)
                                                )
                                            } else {
                                                format!("Spirit: {:.0}", q20_sp)
                                            };
                                            if draw_equip_toggle_pill(
                                                ui,
                                                &format!("Spirit {:.0}", q20_sp),
                                                has_equip_rows,
                                                equip_active,
                                            )
                                            .on_hover_text(tip)
                                            .clicked()
                                                && has_equip_rows
                                            {
                                                equip_pill_toggled = true;
                                            }
                                        }
                                    }
                                    let triage = triage_item(&item);
                                    if item.rarity.is_gear() && triage.route != ItemRoute::CraftingBase {
                                        if let Some(ap) = &item.armour_props {
                                            let unmod = item.is_unmodifiable();
                                            let q20_ar = ap.q20_ar(item.quality, unmod).unwrap_or(0.0);
                                            let q20_ev = ap.q20_ev(item.quality, unmod).unwrap_or(0.0);
                                            let q20_es = ap.q20_es(item.quality, unmod).unwrap_or(0.0);
                                            let mut parts = Vec::new();
                                            let mut tip_lines = Vec::new();
                                            let show_raw = !unmod && item.quality.unwrap_or(0) < 20;
                                            if q20_ar >= 50.0 {
                                                parts.push(format!("AR {:.0}", q20_ar));
                                                if show_raw {
                                                    tip_lines.push(format!("Armour: {:.0} (Q20; raw {:.0})", q20_ar, ap.armour.unwrap_or(0.0)));
                                                } else {
                                                    tip_lines.push(format!("Armour: {:.0}", q20_ar));
                                                }
                                            }
                                            if q20_ev >= 50.0 {
                                                parts.push(format!("EV {:.0}", q20_ev));
                                                if show_raw {
                                                    tip_lines.push(format!("Evasion: {:.0} (Q20; raw {:.0})", q20_ev, ap.evasion.unwrap_or(0.0)));
                                                } else {
                                                    tip_lines.push(format!("Evasion: {:.0}", q20_ev));
                                                }
                                            }
                                            if q20_es >= 30.0 {
                                                parts.push(format!("ES {:.0}", q20_es));
                                                if show_raw {
                                                    tip_lines.push(format!("Energy Shield: {:.0} (Q20; raw {:.0})", q20_es, ap.energy_shield.unwrap_or(0.0)));
                                                } else {
                                                    tip_lines.push(format!("Energy Shield: {:.0}", q20_es));
                                                }
                                            }
                                            if !parts.is_empty() {
                                                tip_lines.push(if has_equip_rows {
                                                    "Click to toggle filter on/off (Enter to re-search Trade2)".to_string()
                                                } else {
                                                    "(Auto-applied to Trade2 search)".to_string()
                                                });
                                                if draw_equip_toggle_pill(ui, &parts.join(" · "), has_equip_rows, equip_active)
                                                    .on_hover_text(tip_lines.join("\n"))
                                                    .clicked()
                                                    && has_equip_rows
                                                {
                                                    equip_pill_toggled = true;
                                                }
                                            }
                                        }
                                    }
                                    theme::meta_pill(ui, triage.route.label(), theme::GOLD);
                                    let badge_col = match triage.badge {
                                        TriageBadge::HighPotential => theme::STATUS_GOOD,
                                        TriageBadge::CraftingBase => theme::GOLD,
                                        TriageBadge::Check => theme::TEXT_SECONDARY,
                                        TriageBadge::Trash => theme::STATUS_BAD,
                                    };
                                    ui.horizontal(|ui| {
                                        theme::meta_pill(
                                            ui,
                                            &format!("{} · {}", triage.badge.label(), triage.score),
                                            badge_col,
                                        );
                                    })
                                    .response
                                    .on_hover_text(&triage.reason);
                                    let lookup_name = item
                                        .name
                                        .as_deref()
                                        .filter(|n| !n.is_empty() && item.rarity == Rarity::Unique)
                                        .unwrap_or(&item.base_type);
                                    if !lookup_name.is_empty() {
                                        let slug = lookup_name.replace(' ', "_");
                                        if draw_micro_link_btn(ui, "PoE2DB")
                                            .on_hover_text("Open item page on poe2db.tw")
                                            .clicked()
                                        {
                                            win::open_url_browser(&format!(
                                                "https://poe2db.tw/us/{}",
                                                percent_encode_query(&slug)
                                            ));
                                        }
                                        if draw_micro_link_btn(ui, "Wiki")
                                            .on_hover_text("Open item page on poe2wiki.net")
                                            .clicked()
                                        {
                                            win::open_url_browser(&format!(
                                                "https://www.poe2wiki.net/wiki/{}",
                                                percent_encode_query(&slug)
                                            ));
                                        }
                                        if item.rarity.is_gear()
                                            && !item.corrupted
                                            && !item.mirrored
                                            && !item.sanctified && draw_micro_link_btn(ui, "CoE2")
                                                .on_hover_text("Import into Craft of Exile 2")
                                                .clicked()
                                            {
                                                win::open_url_browser(&format!(
                                                    "https://www.craftofexile.com/?game=poe2&eimport={}",
                                                    percent_encode_query(&item.raw_text)
                                                ));
                                            }
                                    }
                                });
                            });
                        });
                    });

                    ui.add_space(8.0);

                    if equip_pill_toggled {
                        let new_en = !equip_active;
                        for row in &mut self.editable_filters {
                            if row.kind == "equip" {
                                row.enabled = new_en;
                            }
                        }
                        self.local_filter_dirty = true;
                        if let Some(cur) = self.current_result.clone() {
                            if !cur.listing_pool.is_empty() {
                                let updated = self.current_engine().re_estimate_local(
                                    &cur,
                                    &self.editable_filters,
                                    self.instant_buyout_only && !cur.used_offline_fallback,
                                );
                                self.current_result = Some(updated);
                                self.selected_listing_idx = None;
                            }
                        }
                        ctx.request_repaint();
                    }

                    if let Some(res) = res_opt {
                        let est = &res.estimate;
                        let chaos_ex = res.chaos_in_ex.or(self.chaos_in_ex);
                        let is_div = res
                            .divine_in_ex
                            .map(|d| est.list_price_ex >= d)
                            .unwrap_or(false);
                        let is_chaos = should_display_chaos(
                            est.list_price_ex,
                            res.divine_in_ex,
                            chaos_ex,
                        );
                        let hero_orb = if is_div {
                            divine_icon
                        } else if is_chaos {
                            chaos_icon.or(exalt_icon)
                        } else {
                            exalt_icon
                        };
                        let thin_live = res.source == PriceSource::Trade && est.n_used < 3;
                        let hero_tip = format_price_tooltip(
                            est.list_price_ex,
                            res.divine_in_ex,
                            chaos_ex,
                        );

                        // Hero price card.
                        theme::gothic_card(ui, theme::GOTHIC_FILIGREE, |ui| {
                            ui.set_width(ui.available_width());
                            if let Some(err) = &res.error {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(format!("Error: {}", err))
                                            .color(theme::STATUS_BAD),
                                    );
                                    if ui.add(theme::primary_btn("Retry")).clicked() {
                                        let ov = (!self.editable_filters.is_empty())
                                            .then(|| self.editable_filters.clone());
                                        self.start_price_check(
                                            item.clone(),
                                            self.current_mode,
                                            ov,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                    if let Some(url) = &res.trade_url {
                                        if ui.add(theme::secondary_btn("Trade ↗")).clicked() {
                                            win::open_url_browser(url);
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                            }

                            ui.horizontal(|ui| {
                                if est.list_price_ex > 0.0 {
                                    icons::draw_inline_icon(ui, hero_orb, 22.0);
                                    let hero_lbl = ui.label(
                                        RichText::new(format_price_market(
                                            est.list_price_ex,
                                            res.divine_in_ex,
                                            chaos_ex,
                                        ))
                                        .size(23.0)
                                        .strong()
                                        .color(theme::GOLD),
                                    );
                                    if !hero_tip.is_empty() {
                                        hero_lbl.on_hover_text(&hero_tip);
                                    }
                                } else if !self.loading {
                                    ui.label(
                                        RichText::new("Not enough data")
                                            .size(20.0)
                                            .strong()
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                                if self.loading {
                                    ui.spinner();
                                    let wait_msg = self
                                        .current_engine()
                                        .current_rate_limit_wait()
                                        .filter(|w| w.as_secs() >= 1)
                                        .map(|w| {
                                            format!("Waiting {}s for Trade API…", w.as_secs())
                                        })
                                        .unwrap_or_else(|| "Refining...".to_string());
                                    if wait_msg.starts_with("Waiting ") {
                                        ctx.request_repaint_after(Duration::from_millis(250));
                                    }
                                    ui.label(
                                        RichText::new(wait_msg)
                                            .size(theme::FONT_SM)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                            });
                            ui.add_space(3.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(5.0, 4.0);
                                theme::meta_pill(
                                    ui,
                                    &format!(
                                        "{} {}%",
                                        est.confidence.label().to_uppercase(),
                                        est.confidence_pct
                                    ),
                                    theme::confidence_color(est.confidence),
                                );
                                theme::meta_pill(ui, res.source.label(), theme::TEXT_SECONDARY);
                                let vel_col = match res.velocity.velocity_48h_pct {
                                    Some(p) if p >= 5.0 => theme::STATUS_GOOD,
                                    Some(p) if p <= -5.0 => theme::STATUS_BAD,
                                    _ => theme::TEXT_MUTED,
                                };
                                theme::meta_pill(ui, &res.velocity.label, vel_col);
                                if thin_live && !self.loading {
                                    theme::meta_pill(
                                        ui,
                                        &format!("Low Sample ({} comps)", est.n_used),
                                        theme::STATUS_WARN,
                                    );
                                }
                                if let Some(fb_note) = &res.fallback_note {
                                    ui.horizontal(|ui| {
                                        theme::meta_pill(ui, fb_note, theme::STATUS_WARN);
                                    })
                                    .response
                                    .on_hover_text(
                                        "Initial Instant Buyout search had < 3 comps; auto-expanded with spare API tokens",
                                    );
                                }
                                if let Some(ms) = self.last_check_ms {
                                    if !self.loading {
                                        theme::meta_pill(ui, &format!("{} ms", ms), theme::TEXT_MUTED);
                                    }
                                }
                            });

                            ui.add_space(6.0);

                            // Uniform 3-tile KPI strip.
                            let quick_txt = if thin_live {
                                "—".to_string()
                            } else {
                                format_price_short_market(
                                    est.quick_sell_ex,
                                    res.divine_in_ex,
                                    chaos_ex,
                                )
                            };
                            let quick_tip = if thin_live {
                                "Need at least 3 live listings for a reliable quick-sell price"
                                    .to_string()
                            } else {
                                format_price_tooltip(est.quick_sell_ex, res.divine_in_ex, chaos_ex)
                            };
                            let no_fair_range = res.source == PriceSource::Trade && est.n_used < 2;
                            let fair_range = if no_fair_range {
                                "—".to_string()
                            } else if est.high_ex > est.fair_low_ex && est.fair_low_ex > 0.0 {
                                format!(
                                    "{} – {}",
                                    format_price_short_market(
                                        est.fair_low_ex,
                                        res.divine_in_ex,
                                        chaos_ex
                                    ),
                                    format_price_short_market(
                                        est.high_ex,
                                        res.divine_in_ex,
                                        chaos_ex
                                    )
                                )
                            } else {
                                format_price_short_market(
                                    est.list_price_ex,
                                    res.divine_in_ex,
                                    chaos_ex,
                                )
                            };
                            let fair_tip = if no_fair_range {
                                "Need at least 2 live listings for a fair market range".to_string()
                            } else if est.high_ex > est.fair_low_ex && est.fair_low_ex > 0.0 {
                                format_range_tooltip(
                                    est.fair_low_ex,
                                    est.high_ex,
                                    res.divine_in_ex,
                                    chaos_ex,
                                )
                            } else {
                                format_price_tooltip(est.list_price_ex, res.divine_in_ex, chaos_ex)
                            };
                            ui.columns(3, |cols| {
                                kpi_mini_tile(
                                    &mut cols[0],
                                    "QUICK SELL",
                                    &quick_txt,
                                    if thin_live {
                                        theme::TEXT_MUTED
                                    } else {
                                        theme::TEXT_PRIMARY
                                    },
                                    theme::BG_ELEVATED,
                                    theme::BORDER,
                                    (!quick_tip.is_empty()).then_some(quick_tip.as_str()),
                                );
                                kpi_mini_tile(
                                    &mut cols[1],
                                    "FAIR MARKET",
                                    &fair_range,
                                    if no_fair_range {
                                        theme::TEXT_MUTED
                                    } else {
                                        theme::GOLD
                                    },
                                    theme::GOLD_BG,
                                    theme::GOLD_DIM,
                                    (!fair_tip.is_empty()).then_some(fair_tip.as_str()),
                                );
                                kpi_mini_tile(
                                    &mut cols[2],
                                    "CONFIDENCE",
                                    &format!("{}% {}", est.confidence_pct, est.confidence.label()),
                                    theme::confidence_color(est.confidence),
                                    theme::BG_ELEVATED,
                                    theme::BORDER,
                                    None,
                                );
                            });

                            if !thin_live && est.high_ex > est.quick_sell_ex {
                                ui.add_space(6.0);
                                theme::draw_price_range_bar(
                                    ui,
                                    est.quick_sell_ex,
                                    est.list_price_ex,
                                    est.high_ex,
                                );
                            }

                            ui.add_space(6.0);

                            // Uniform recommendation banner.
                            let rec_col = if res.recommendation.contains("Vendor") {
                                theme::STATUS_BAD
                            } else if res.recommendation.contains("uncertain")
                                || res.recommendation.contains("Too few")
                                || res.recommendation.contains("Sample too low")
                                || res.recommendation.contains("Low confidence")
                            {
                                theme::STATUS_WARN
                            } else {
                                theme::STATUS_GOOD
                            };
                            egui::Frame::new()
                                .fill(theme::BG_ELEVATED)
                                .stroke(Stroke::new(1.0_f32, theme::BORDER))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(9, 6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let rec_lbl = ui.label(
                                        RichText::new(&res.recommendation)
                                            .strong()
                                            .color(rec_col),
                                    );
                                    if !hero_tip.is_empty() {
                                        rec_lbl.on_hover_text(&hero_tip);
                                    }
                                });

                            if let Some(fb) = &res.floor_bracket {
                                ui.add_space(4.0);
                                let mut fb_tip = format_price_tooltip(
                                    fb.best_floor_ex,
                                    res.divine_in_ex,
                                    chaos_ex,
                                );
                                if !fb.subsets.is_empty() {
                                    fb_tip.push_str("\n\nTested subsets:");
                                    for s in &fb.subsets {
                                        fb_tip.push_str(&format!(
                                            "\n• w/o \"{}\": ≥ {} (med {}, {} comps)",
                                            s.dropped_label,
                                            format_price_short_market(
                                                s.floor_ex,
                                                res.divine_in_ex,
                                                chaos_ex
                                            ),
                                            format_price_short_market(
                                                s.median_ex,
                                                res.divine_in_ex,
                                                chaos_ex
                                            ),
                                            s.n_used
                                        ));
                                    }
                                }
                                egui::Frame::new()
                                    .fill(theme::BG_ELEVATED)
                                    .stroke(Stroke::new(1.0_f32, theme::STATUS_GOOD))
                                    .corner_radius(CornerRadius::same(5))
                                    .inner_margin(Margin::symmetric(9, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            let fl_txt = format!(
                                                "Confirmed Floor: ≥ {}",
                                                format_price_market(
                                                    fb.best_floor_ex,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                )
                                            );
                                            ui.label(
                                                RichText::new(fl_txt)
                                                    .strong()
                                                    .color(theme::STATUS_GOOD),
                                            )
                                            .on_hover_text(&fb_tip);
                                            let sub_lbl = format!(
                                                "without \"{}\" ({} comps){}",
                                                fb.best_dropped_label,
                                                fb.best_n_used,
                                                if fb.stopped_for_rate_limit {
                                                    " (partial)"
                                                } else {
                                                    ""
                                                }
                                            );
                                            ui.label(
                                                RichText::new(sub_lbl)
                                                    .size(theme::FONT_SM)
                                                    .color(theme::TEXT_MUTED),
                                            )
                                            .on_hover_text(&fb_tip);
                                            if let Some(url) = &fb.best_trade_url {
                                                if ui
                                                    .add(theme::secondary_btn("Comps ↗"))
                                                    .clicked()
                                                {
                                                    win::open_url_browser(url);
                                                }
                                            }
                                        });
                                    });
                            }

                            if res.socketable_value_ex >= 5.0 && est.list_price_ex > 0.0 {
                                ui.add_space(3.0);
                                let sock_tip = format!(
                                    "Socketed augments value (~cur exchange):\n{}\n\nNot added to item price: extraction requires an Orb of Extraction and overwriting destroys them.",
                                    format_price_tooltip(
                                        res.socketable_value_ex,
                                        res.divine_in_ex,
                                        chaos_ex
                                    )
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Socketed augments: ~{} (not added to item price)",
                                        format_price_short_market(
                                            res.socketable_value_ex,
                                            res.divine_in_ex,
                                            chaos_ex
                                        )
                                    ))
                                    .size(theme::FONT_SM)
                                    .color(theme::GOLD),
                                )
                                .on_hover_text(sock_tip);
                            }
                            if res.source == PriceSource::Ninja && est.list_price_ex > 0.0 {
                                if let Some((cur, max)) = item.stack_size {
                                    if max > 1 && cur > 0 {
                                        let each_ex = est.list_price_ex / cur as f64;
                                        let full_ex = each_ex * max as f64;
                                        ui.add_space(2.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Stack ×{}: {}  ·  Full ×{}: {}",
                                                cur,
                                                format_price_short_market(
                                                    est.list_price_ex,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                ),
                                                max,
                                                format_price_short_market(
                                                    full_ex,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                )
                                            ))
                                            .size(theme::FONT_SM)
                                            .color(theme::TEXT_SECONDARY),
                                        );
                                    }
                                }
                            }
                            if res.source == PriceSource::Trade {
                                if let Some((q25, _q50, q75, n)) = res.ml_estimate {
                                    if n >= 15 {
                                        let mut ml_tip = format_range_tooltip(
                                            q25,
                                            q75,
                                            res.divine_in_ex,
                                            chaos_ex,
                                        );
                                        if !res.ml_drivers.is_empty() {
                                            ml_tip.push_str("\n\nTop value drivers:");
                                            for (name, pct) in &res.ml_drivers {
                                                ml_tip.push_str(&format!("\n• {}: {:+.0}%", name, pct));
                                            }
                                        }
                                        let ml_txt = if est.n_used < 3 {
                                            format!(
                                                "Rough slot ML ballpark: {} – {} ({} slot samples — not enough live comps)",
                                                format_price_short_market(
                                                    q25,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                ),
                                                format_price_short_market(
                                                    q75,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                ),
                                                n
                                            )
                                        } else {
                                            format!(
                                                "ML reference: {} – {} ({} slot samples)",
                                                format_price_short_market(
                                                    q25,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                ),
                                                format_price_short_market(
                                                    q75,
                                                    res.divine_in_ex,
                                                    chaos_ex
                                                ),
                                                n
                                            )
                                        };
                                        let ml_lbl = ui.label(
                                            RichText::new(ml_txt)
                                                .size(theme::FONT_SM)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                        if !ml_tip.is_empty() {
                                            ml_lbl.on_hover_text(ml_tip);
                                        }
                                    }
                                }
                            }

                            if est.n_raw > 0 || res.knn_estimate.is_some() || !est.notes.is_empty() {
                                ui.add_space(4.0);
                                if est.n_raw > 0 {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}/{} valid listings after anti-bait & seller dedupe",
                                            est.n_used, est.n_raw
                                        ))
                                        .size(theme::FONT_SM)
                                        .color(theme::TEXT_MUTED),
                                    );
                                }
                                if let Some((knn_ex, n)) = res.knn_estimate {
                                    ui.label(
                                        RichText::new(format!(
                                            "Local model: {} ({} similar cached)",
                                            format_price(knn_ex, res.divine_in_ex),
                                            n
                                        ))
                                        .size(theme::FONT_SM)
                                        .color(theme::TEXT_SECONDARY),
                                    );
                                }
                                for note in &est.notes {
                                    ui.label(
                                        RichText::new(format!("• {}", note))
                                            .size(theme::FONT_SM)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                            }
                        });

                        ui.add_space(8.0);

                        // Uniform mode switcher + action row.
                        ui.horizontal_wrapped(|ui| {
                            let current_mode = self.current_mode;
                            theme::pill_track_frame().show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    if theme::segmented_btn(
                                        ui,
                                        "Broad",
                                        current_mode == SearchMode::Broad,
                                    )
                                    .clicked()
                                    {
                                        self.start_price_check(
                                            item.clone(),
                                            SearchMode::Broad,
                                            None,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                    if theme::segmented_btn(
                                        ui,
                                        "Standard",
                                        current_mode == SearchMode::Standard,
                                    )
                                    .clicked()
                                    {
                                        self.start_price_check(
                                            item.clone(),
                                            SearchMode::Standard,
                                            None,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                    if theme::segmented_btn(
                                        ui,
                                        "Narrow",
                                        current_mode == SearchMode::Narrow,
                                    )
                                    .clicked()
                                    {
                                        self.start_price_check(
                                            item.clone(),
                                            SearchMode::Narrow,
                                            None,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                });
                            });

                            theme::pill_track_frame().show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    if theme::segmented_btn(ui, "Pseudo", self.use_pseudo).clicked()
                                        && !self.use_pseudo
                                    {
                                        self.use_pseudo = true;
                                        self.start_price_check(
                                            item.clone(),
                                            self.current_mode,
                                            None,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                    if theme::segmented_btn(ui, "Explicit", !self.use_pseudo)
                                        .clicked()
                                        && self.use_pseudo
                                    {
                                        self.use_pseudo = false;
                                        self.start_price_check(
                                            item.clone(),
                                            self.current_mode,
                                            None,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                });
                            });

                            if has_dual_preset(&item) && self.current_mode != SearchMode::Broad {
                                let active_base = self.base_preset_override.unwrap_or_else(|| {
                                    triage_item(&item).route == ItemRoute::CraftingBase
                                });
                                theme::pill_track_frame().show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 2.0;
                                        if theme::segmented_btn(ui, "Wearable", !active_base)
                                            .clicked()
                                            && active_base
                                        {
                                            self.base_preset_override = Some(false);
                                            self.start_price_check(
                                                item.clone(),
                                                self.current_mode,
                                                None,
                                                ctx,
                                                false,
                                                true,
                                            );
                                        }
                                        if theme::segmented_btn(ui, "Base", active_base)
                                            .clicked()
                                            && !active_base
                                        {
                                            self.base_preset_override = Some(true);
                                            self.start_price_check(
                                                item.clone(),
                                                self.current_mode,
                                                None,
                                                ctx,
                                                false,
                                                true,
                                            );
                                        }
                                    });
                                });
                            }

                            theme::pill_track_frame().show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    if theme::segmented_btn(ui, "Buyout", self.instant_buyout_only)
                                        .clicked()
                                        && !self.instant_buyout_only
                                    {
                                        self.instant_buyout_only = true;
                                        if !res.listing_pool.is_empty() {
                                            let eng = self.current_engine();
                                            let updated = eng.re_estimate_local(
                                                &res,
                                                &self.editable_filters,
                                                true,
                                            );
                                            self.current_result = Some(updated);
                                            self.local_filter_dirty = true;
                                            self.selected_listing_idx = None;
                                        } else {
                                            self.start_price_check(
                                                item.clone(),
                                                self.current_mode,
                                                None,
                                                ctx,
                                                false,
                                                true,
                                            );
                                        }
                                    }
                                    if theme::segmented_btn(ui, "All", !self.instant_buyout_only)
                                        .clicked()
                                        && self.instant_buyout_only
                                    {
                                        self.instant_buyout_only = false;
                                        self.start_price_check(
                                            item.clone(),
                                            self.current_mode,
                                            None,
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                });
                            });

                            if ui.add(theme::secondary_btn("Live")).clicked() {
                                self.start_price_check(
                                    item.clone(),
                                    self.current_mode,
                                    None,
                                    ctx,
                                    false,
                                    true,
                                );
                            }
                            let research_btn = if self.local_filter_dirty {
                                theme::primary_btn("Re-Search Live")
                            } else {
                                theme::secondary_btn("Re-Search Live")
                            };
                            if ui
                                .add(research_btn)
                                .on_hover_text("Run a fresh Trade2 search with your active filters (or press Enter)")
                                .clicked()
                            {
                                let ov = self.editable_filters.clone();
                                self.start_price_check(
                                    item.clone(),
                                    self.current_mode,
                                    Some(ov),
                                    ctx,
                                    false,
                                    true,
                                );
                            }
                            if (res.estimate.n_used == 0 || res.listings.is_empty())
                                && res.error.is_none()
                                && item.rarity.is_gear()
                            {
                                if let Some(relaxed) =
                                    PriceEngine::build_relaxed_filters(&item, &self.editable_filters)
                                {
                                    if ui
                                        .add(theme::primary_btn("Relax & Retry"))
                                        .on_hover_text("Widen bounds (-15%) and drop lowest mod (1 search)")
                                        .clicked()
                                    {
                                        self.editable_filters = relaxed.clone();
                                        self.start_price_check(
                                            item.clone(),
                                            self.current_mode,
                                            Some(relaxed),
                                            ctx,
                                            false,
                                            true,
                                        );
                                    }
                                }
                            }
                            if (res.estimate.n_used < 3 || res.listings.is_empty())
                                && res.error.is_none()
                                && item.rarity.is_gear()
                                && !self.loading
                            {
                                let subsets = PriceEngine::build_floor_subsets(
                                    &item,
                                    &self.editable_filters,
                                );
                                if !subsets.is_empty() && ui
                                        .add(theme::secondary_btn("Find Floor"))
                                        .on_hover_text(format!(
                                            "Test up to {} Leave-One-Out subsets to establish a minimum price floor",
                                            subsets.len()
                                        ))
                                        .clicked()
                                    {
                                        if let Some(h) = self.active_price_task.take() {
                                            h.abort();
                                        }
                                        self.loading = true;
                                        let seq = self.current_seq;
                                        let eng = self.current_engine();
                                        let item_c = item.clone();
                                        let mode_c = self.current_mode;
                                        let filters_c = self.editable_filters.clone();
                                        let tx = self.tx.clone();
                                        let ctx_c = ctx.clone();
                                        let mut cfg_c = self.config.search_config();
                                        cfg_c.use_pseudo = self.use_pseudo;
                                        cfg_c.listing_status = if self.instant_buyout_only {
                                            "securable".to_string()
                                        } else {
                                            "any".to_string()
                                        };
                                        let handle = self.rt.spawn(async move {
                                            let res = eng
                                                .find_floor_bracket(
                                                    item_c,
                                                    mode_c,
                                                    filters_c,
                                                    Some(cfg_c),
                                                )
                                                .await;
                                            let (bracket, error) = match res {
                                                Ok(b) => (b, None),
                                                Err(e) => (None, Some(e)),
                                            };
                                            let _ = tx.send(AppEvent::FloorBracketResult {
                                                seq,
                                                bracket,
                                                error,
                                            });
                                            ctx_c.request_repaint();
                                        });
                                        self.active_price_task = Some(handle);
                                    }
                            }
                            if item.is_fractured
                                && !item.corrupted
                                && res.estimate.list_price_ex < 60.0
                                && res.source == PriceSource::Trade
                                && !self.loading && ui
                                    .add(theme::secondary_btn("Fractured Base"))
                                    .on_hover_text("Check price of the fractured base alone (1 search)")
                                    .clicked()
                                {
                                    if let Some(h) = self.active_price_task.take() {
                                        h.abort();
                                    }
                                    self.loading = true;
                                    let seq = self.current_seq;
                                    let eng = self.current_engine();
                                    let item_c = item.clone();
                                    let tx = self.tx.clone();
                                    let ctx_c = ctx.clone();
                                    let mut cfg_c = self.config.search_config();
                                    cfg_c.listing_status = if self.instant_buyout_only {
                                        "securable".to_string()
                                    } else {
                                        "any".to_string()
                                    };
                                    let handle = self.rt.spawn(async move {
                                        let est = eng
                                            .check_fractured_floor_only(item_c, Some(cfg_c))
                                            .await;
                                        let _ = tx.send(AppEvent::FracturedFloorResult {
                                            seq,
                                            estimate: est,
                                        });
                                        ctx_c.request_repaint();
                                    });
                                    self.active_price_task = Some(handle);
                                }
                            if !(item.is_ninja_candidate() && res.source == PriceSource::Ninja) {
                                let mut currency = self.config.trade_currency;
                                egui::ComboBox::from_id_salt("trade_listing_currency")
                                    .selected_text(currency.label())
                                    .show_ui(ui, |ui| {
                                        for option in TradeCurrency::OPTIONS {
                                            ui.selectable_value(&mut currency, option, option.label());
                                        }
                                    });
                                if currency != self.config.trade_currency {
                                    self.config.trade_currency = currency;
                                    let _ = self.config.save();
                                    self.current_engine().set_trade_currency(currency);
                                    self.start_price_check(
                                        item.clone(), self.current_mode, Some(self.editable_filters.clone()),
                                        ctx, false, true,
                                    );
                                    return;
                                }
                            }
                            let live_trade_url = if self.local_filter_dirty || res.trade_url.is_none() {
                                let eng = self.current_engine();
                                let mut cfg_u = self.config.search_config();
                                cfg_u.use_pseudo = self.use_pseudo;
                                cfg_u.force_base_preset = self.base_preset_override;
                                cfg_u.listing_status = if self.instant_buyout_only {
                                    "securable".to_string()
                                } else {
                                    "any".to_string()
                                };
                                let db = eng.stats.read().unwrap_or_else(|e| e.into_inner());
                                let (q, _) = poe2_price_core::build_query_with_meta(
                                    &item,
                                    &db,
                                    self.current_mode,
                                    &cfg_u,
                                    (!self.editable_filters.is_empty())
                                        .then(|| self.editable_filters.clone()),
                                    None,
                                );
                                Some(TradeClient::trade_query_url(&self.config.league, &q))
                            } else {
                                res.trade_url.clone()
                            };
                            if let Some(url) = &live_trade_url {
                                if ui
                                    .add(theme::secondary_btn("Trade ↗"))
                                    .on_hover_text(if self.local_filter_dirty {
                                        "Open current edited filters directly on Trade2 (0 API calls)"
                                    } else {
                                        "Open search on pathofexile.com/trade2"
                                    })
                                    .clicked()
                                {
                                    win::open_url_browser(url);
                                }
                            }
                            if ui.add(theme::secondary_btn("+ Session")).clicked() {
                                let raw = item.raw_text.clone();
                                self.enqueue_session_item(item.clone(), raw.clone(), false);
                                self.apply_result_to_session(&raw, &res, self.loading);
                                self.set_toast("Saved to session", 2);
                            }
                        });

                        ui.add_space(8.0);

                        // Filters card.
                        if self.editable_filters.iter().any(|r| r.kind != "equip") {
                            let mut filter_changed = false;
                            let pool_count = res.listing_pool.len();
                            let local_matched = res.pool_matched;
                            theme::gothic_card(ui, theme::GOTHIC_LINE, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Filters").strong().color(theme::GOLD));
                                    let preset = poe2_price_core::unique_roll_filters(&item, &self.editable_filters);
                                    if !preset.is_empty() {
                                        ui.label(RichText::new("Matching unique rolls").color(theme::TEXT_MUTED))
                                            .on_hover_text(preset.join(" · "));
                                    }
                                    if pool_count > 0 {
                                        theme::meta_pill(
                                            ui,
                                            &format!("Local: {} / {}", local_matched, pool_count),
                                            if self.local_filter_dirty {
                                                theme::GOLD
                                            } else {
                                                theme::TEXT_MUTED
                                            },
                                        );
                                    }
                                    if self.local_filter_dirty {
                                        theme::meta_pill(
                                            ui,
                                            "Modified — Enter / Re-Search Live",
                                            theme::GOLD,
                                        );
                                    }
                                });
                                ui.add_space(3.0);
                                let mod_chars = ((content_w - 255.0).max(70.0) / 6.8).clamp(10.0, 36.0) as usize;
                                egui::ScrollArea::horizontal()
                                    .id_salt("filters_hscroll")
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        egui::Grid::new("filters_grid")
                                            .striped(true)
                                            .num_columns(5)
                                            .spacing([6.0, 4.0])
                                            .show(ui, |ui| {
                                                ui.label("");
                                                ui.label(
                                                    RichText::new("Mod")
                                                        .size(theme::FONT_SM)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                                ui.label(
                                                    RichText::new("Val")
                                                        .size(theme::FONT_SM)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                                ui.label(
                                                    RichText::new("Min")
                                                        .size(theme::FONT_SM)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                                ui.label(
                                                    RichText::new("Max")
                                                        .size(theme::FONT_SM)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                                ui.end_row();

                                                for row in &mut self.editable_filters {
                                                    if row.kind == "equip" {
                                                        continue;
                                                    }
                                                    if ui.checkbox(&mut row.enabled, "").changed() {
                                                        filter_changed = true;
                                                    }
                                                    let lines: Vec<&str> = row.label.lines().collect();
                                                    let header = match (row.mod_name.as_deref(), row.affix_tag.as_deref()) {
                                                        (Some(n), Some(t)) => format!("\"{}\" [{} · {}]", n, row.kind, t),
                                                        (Some(n), None) => format!("\"{}\" [{}]", n, row.kind),
                                                        (None, Some(t)) => format!("[{} · {}]", row.kind, t),
                                                        (None, None) => format!("[{}]", row.kind),
                                                    };
                                                    let hover = format!("{}\n{}", header, row.label);
                                                    ui.horizontal(|ui| {
                                                        ui.spacing_mut().item_spacing.x = 4.0;
                                                        let kind_col = if row.kind == "pseudo" {
                                                            theme::GOLD
                                                        } else {
                                                            theme::TEXT_MUTED
                                                        };
                                                        theme::meta_pill(
                                                            ui,
                                                            &row.kind[..row.kind.len().min(3)],
                                                            kind_col,
                                                        );
                                                        if let Some(ref tag) = row.affix_tag {
                                                            theme::affix_tier_mark(ui, tag);
                                                        }
                                                        if lines.len() >= 2 {
                                                            let clicked = ui
                                                                .vertical(|ui| {
                                                                    ui.spacing_mut().item_spacing.y = 0.0;
                                                                    let mut c = ui
                                                                        .add(
                                                                            egui::Label::new(truncate_str(lines[0], mod_chars))
                                                                                .sense(egui::Sense::click()),
                                                                        )
                                                                        .on_hover_text(&hover)
                                                                        .clicked();
                                                                    for sub in &lines[1..] {
                                                                        c |= ui
                                                                            .add(
                                                                                egui::Label::new(
                                                                                    RichText::new(truncate_str(sub, mod_chars))
                                                                                        .size(theme::FONT_XS)
                                                                                        .color(theme::TEXT_SECONDARY),
                                                                                )
                                                                                .sense(egui::Sense::click()),
                                                                            )
                                                                            .on_hover_text(&hover)
                                                                            .clicked();
                                                                    }
                                                                    c
                                                                })
                                                                .inner;
                                                            if clicked {
                                                                row.enabled = !row.enabled;
                                                                filter_changed = true;
                                                            }
                                                        } else if ui
                                                            .add(
                                                                egui::Label::new(truncate_str(&row.label, mod_chars))
                                                                    .sense(egui::Sense::click()),
                                                            )
                                                            .on_hover_text(&hover)
                                                            .clicked()
                                                        {
                                                            row.enabled = !row.enabled;
                                                            filter_changed = true;
                                                        }
                                                    });
                                                    let is_decimal = row.value > 0.0
                                                        && row.value < 5.0
                                                        && (row.value - row.value.round()).abs()
                                                            >= 1e-6;
                                                    let drag_speed =
                                                        if is_decimal { 0.01 } else { 1.0 };
                                                    let fmt_filter_val = |v: f64| -> String {
                                                        if (v - v.round()).abs() < 1e-6 {
                                                            format!("{:.0}", v)
                                                        } else {
                                                            format!("{:.2}", v)
                                                                .trim_end_matches('0')
                                                                .trim_end_matches('.')
                                                                .to_string()
                                                        }
                                                    };
                                                    if row.extra_stats.is_empty() {
                                                        if let Some((lo, hi)) = row.roll_bounds {
                                                            ui.vertical(|ui| {
                                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                                let frac = if hi > lo {
                                                                    ((row.value - lo) / (hi - lo)).clamp(0.0, 1.0)
                                                                } else {
                                                                    1.0
                                                                };
                                                                let roll_pct = (frac * 100.0).round() as u32;
                                                                let bar_tip = format!(
                                                                    "Roll range: {}–{} ({}%)",
                                                                    fmt_filter_val(lo),
                                                                    fmt_filter_val(hi),
                                                                    roll_pct
                                                                );
                                                                ui.label(fmt_filter_val(row.value))
                                                                    .on_hover_text(&bar_tip);
                                                                let (br, _) = ui.allocate_exact_size(
                                                                    egui::vec2(34.0, 3.0),
                                                                    egui::Sense::hover(),
                                                                );
                                                                let p = ui.painter();
                                                                p.rect_filled(br, CornerRadius::same(1), theme::BG_SLOT);
                                                                let fill_col = if roll_pct >= 99 {
                                                                    theme::STATUS_GOOD
                                                                } else if roll_pct >= 80 {
                                                                    theme::GOLD
                                                                } else {
                                                                    theme::TEXT_MUTED
                                                                };
                                                                let fill_rect = egui::Rect::from_min_size(
                                                                    br.min,
                                                                    egui::vec2((br.width() * frac as f32).max(2.0), br.height()),
                                                                );
                                                                p.rect_filled(fill_rect, CornerRadius::same(1), fill_col);
                                                            });
                                                        } else {
                                                            ui.label(fmt_filter_val(row.value));
                                                        }
                                                    } else {
                                                        let mut vals =
                                                            vec![fmt_filter_val(row.value)];
                                                        let mut mins = vec![format!(
                                                            "min {}",
                                                            row.min
                                                                .map(fmt_filter_val)
                                                                .unwrap_or_else(|| "—".into())
                                                        )];
                                                        for es in &row.extra_stats {
                                                            vals.push(fmt_filter_val(es.value));
                                                            mins.push(format!(
                                                                "min {}",
                                                                es.min
                                                                    .map(fmt_filter_val)
                                                                    .unwrap_or_else(|| "—".into())
                                                            ));
                                                        }
                                                        ui.label(vals.join("/"))
                                                            .on_hover_text(format!("Hybrid stats: {}", mins.join(" / ")));
                                                    }

                                                    let mut min_v = row.min.unwrap_or(0.0);
                                                    if ui
                                                        .add(
                                                            egui::DragValue::new(&mut min_v)
                                                                .range(0.0..=99999.0)
                                                                .speed(drag_speed)
                                                                .custom_formatter(|v, _| {
                                                                    if v <= 0.0 {
                                                                        "—".to_string()
                                                                    } else {
                                                                        fmt_filter_val(v)
                                                                    }
                                                                }),
                                                        )
                                                        .changed()
                                                    {
                                                        row.min = (min_v > 0.0).then_some(min_v);
                                                        if min_v > 0.0 {
                                                            row.enabled = true;
                                                        }
                                                        filter_changed = true;
                                                    }

                                                    let mut max_v = row.max.unwrap_or(0.0);
                                                    if ui
                                                        .add(
                                                            egui::DragValue::new(&mut max_v)
                                                                .range(0.0..=99999.0)
                                                                .speed(drag_speed)
                                                                .custom_formatter(|v, _| {
                                                                    if v <= 0.0 {
                                                                        "—".to_string()
                                                                    } else {
                                                                        fmt_filter_val(v)
                                                                    }
                                                                }),
                                                        )
                                                        .changed()
                                                    {
                                                        row.max = (max_v > 0.0).then_some(max_v);
                                                        if max_v > 0.0 {
                                                            row.enabled = true;
                                                        }
                                                        filter_changed = true;
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                    });
                                if !res.unknown_mods.is_empty() {
                                    ui.add_space(4.0);
                                    egui::Frame::new()
                                        .fill(Color32::from_rgba_unmultiplied(190, 128, 42, 22))
                                        .stroke(Stroke::new(1.0_f32, theme::STATUS_WARN.gamma_multiply(0.7)))
                                        .corner_radius(CornerRadius::same(3))
                                        .inner_margin(Margin::symmetric(7, 4))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            let preview = res
                                                .unknown_mods
                                                .iter()
                                                .take(2)
                                                .map(|s| truncate_str(s, 54))
                                                .collect::<Vec<_>>()
                                                .join(" · ");
                                            let extra = res.unknown_mods.len().saturating_sub(2);
                                            let msg = if extra > 0 {
                                                format!("Unrecognized mod(s): {} (+{} more)", preview, extra)
                                            } else {
                                                format!("Unrecognized mod(s): {}", preview)
                                            };
                                            ui.label(
                                                RichText::new(msg)
                                                    .size(theme::FONT_XS)
                                                    .color(theme::STATUS_WARN),
                                            )
                                            .on_hover_text(res.unknown_mods.join("\n"));
                                        });
                                }
                            });
                            if filter_changed && pool_count > 0 {
                                let eng = self.current_engine();
                                let updated = eng.re_estimate_local(
                                    &res,
                                    &self.editable_filters,
                                    self.instant_buyout_only && !res.used_offline_fallback,
                                );
                                self.current_result = Some(updated);
                                self.local_filter_dirty = true;
                                self.selected_listing_idx = None;
                            } else if filter_changed {
                                self.local_filter_dirty = true;
                            }
                            ui.add_space(8.0);
                        }

                        // Listings card.
                        if !res.listings.is_empty() {
                            theme::gothic_card(ui, theme::GOTHIC_LINE, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Listings").strong().color(theme::GOLD));
                                    theme::meta_pill(
                                        ui,
                                        &format!(
                                            "{}{} total",
                                            res.search_total,
                                            if res.search_inexact { "+" } else { "" }
                                        ),
                                        theme::TEXT_SECONDARY,
                                    );
                                });
                                ui.add_space(3.0);
                                let item_chars = ((content_w - 220.0).max(60.0) / 6.8).clamp(10.0, 26.0) as usize;
                                egui::ScrollArea::horizontal()
                                    .id_salt("listings_hscroll")
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                egui::Grid::new("listings_grid")
                                    .striped(true)
                                    .num_columns(5)
                                    .spacing([8.0, 4.0])
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new("Item")
                                                .size(theme::FONT_SM)
                                                .color(theme::TEXT_MUTED),
                                        );
                                        ui.label(
                                            RichText::new("Price")
                                                .size(theme::FONT_SM)
                                                .color(theme::TEXT_MUTED),
                                        );
                                        ui.label(
                                            RichText::new("Eq.")
                                                .size(theme::FONT_SM)
                                                .color(theme::TEXT_MUTED),
                                        );
                                        ui.label(
                                            RichText::new("Type")
                                                .size(theme::FONT_SM)
                                                .color(theme::TEXT_MUTED),
                                        );
                                        ui.label(
                                            RichText::new("Age")
                                                .size(theme::FONT_SM)
                                                .color(theme::TEXT_MUTED),
                                        );
                                        ui.end_row();

                                        for (idx, repeat_cnt) in group_display_listings(&res.listings) {
                                            let l = &res.listings[idx];
                                            let is_sel = self.selected_listing_idx == Some(idx);
                                            let s = &l.item_summary;
                                            let full_title = if !s.name.is_empty() && s.name != s.type_line {
                                                format!("{} — {}", s.name, s.type_line)
                                            } else {
                                                s.type_line.clone()
                                            };
                                            let short_title = if !s.name.is_empty() {
                                                truncate_str(&s.name, item_chars)
                                            } else {
                                                truncate_str(&s.type_line, item_chars)
                                            };
                                            let mkt_col = theme::rarity_color(s.rarity);
                                            let match_pct = (l.similarity_score * 100.0).round() as u32;
                                            let diff_line = l
                                                .diff_summary
                                                .as_deref()
                                                .map(|d| format!("\nMatch {}% (Diff: {})", match_pct, d))
                                                .unwrap_or_else(|| format!("\nMatch {}%", match_pct));
                                            let mods_tip = if s.mods.is_empty() {
                                                format!("{}\nSeller: {}{}", full_title, l.account, diff_line)
                                            } else {
                                                format!(
                                                    "{}\nSeller: {}{}\n\n{}",
                                                    full_title,
                                                    l.account,
                                                    diff_line,
                                                    s.mods.join("\n")
                                                )
                                            };
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 3.0;
                                                let eye_clicked = draw_eye_button(ui, is_sel)
                                                    .on_hover_text(format!(
                                                        "{}\n\nClick to compare side-by-side",
                                                        mods_tip
                                                    ))
                                                    .clicked();
                                                let name_clicked = ui
                                                    .add(
                                                        egui::Button::new(
                                                            RichText::new(short_title)
                                                                .size(theme::FONT_SM)
                                                                .strong()
                                                                .color(if is_sel {
                                                                    theme::GOLD
                                                                } else {
                                                                    mkt_col
                                                                }),
                                                        )
                                                        .fill(if is_sel {
                                                            theme::GOLD_BG
                                                        } else {
                                                            Color32::TRANSPARENT
                                                        })
                                                        .stroke(Stroke::NONE),
                                                    )
                                                    .on_hover_text(&mods_tip)
                                                    .clicked();
                                                if eye_clicked || name_clicked {
                                                    self.selected_listing_idx =
                                                        if is_sel { None } else { Some(idx) };
                                                }
                                            });
                                            let price_txt = format!(
                                                "{} {}",
                                                l.price_amount,
                                                short_currency(&l.currency)
                                            );
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 4.0;
                                                ui.label(if is_sel {
                                                    RichText::new(price_txt).strong().color(theme::GOLD)
                                                } else {
                                                    RichText::new(price_txt).color(theme::TEXT_PRIMARY)
                                                });
                                                if repeat_cnt > 1 {
                                                    ui.horizontal(|ui| {
                                                        theme::meta_pill(
                                                            ui,
                                                            &format!("×{}", repeat_cnt),
                                                            theme::TEXT_SECONDARY,
                                                        );
                                                    })
                                                    .response
                                                    .on_hover_text(format!(
                                                        "Same seller listed {} identical-price non-buyout items",
                                                        repeat_cnt
                                                    ));
                                                }
                                            });
                                            let eq_val = l.adjusted_price_ex.or(l.price_ex);
                                            let eq_txt = eq_val
                                                .map(|ex| {
                                                    format_price_short_market(
                                                        ex,
                                                        res.divine_in_ex,
                                                        chaos_ex,
                                                    )
                                                })
                                                .unwrap_or_else(|| "—".to_string());
                                            let eq_lbl = ui.label(RichText::new(eq_txt).color(theme::GOLD));
                                            let mut eq_tip = eq_val
                                                .map(|ex| {
                                                    format_price_tooltip(
                                                        ex,
                                                        res.divine_in_ex,
                                                        self.chaos_in_ex,
                                                    )
                                                })
                                                .unwrap_or_default();
                                            if l.socketable_value_ex >= 5.0 {
                                                let sock_line = format!(
                                                    "Includes socketed augments (~{})",
                                                    format_price_short(
                                                        l.socketable_value_ex,
                                                        res.divine_in_ex
                                                    )
                                                );
                                                if eq_tip.is_empty() {
                                                    eq_tip = sock_line;
                                                } else {
                                                    eq_tip.push('\n');
                                                    eq_tip.push_str(&sock_line);
                                                }
                                            }
                                            if !eq_tip.is_empty() {
                                                eq_lbl.on_hover_text(eq_tip);
                                            }
                                            let bk_col = match l.buyout_kind {
                                                BuyoutKind::InstantBuyout => theme::STATUS_GOOD,
                                                BuyoutKind::WhisperBuyout => theme::TEXT_SECONDARY,
                                                BuyoutKind::DumpTab => theme::TEXT_MUTED,
                                            };
                                            theme::meta_pill(ui, l.buyout_kind.label(), bk_col);
                                            let is_stale = l
                                                .indexed
                                                .map(|ts| {
                                                    chrono::Utc::now()
                                                        .signed_duration_since(ts)
                                                        .num_hours()
                                                        >= 72
                                                })
                                                .unwrap_or(false);
                                            let age_txt = if is_stale {
                                                format!("{} Stale", format_age(l.indexed))
                                            } else {
                                                format_age(l.indexed)
                                            };
                                            let dot_col = match l.seller_status {
                                                SellerStatus::Online => theme::STATUS_GOOD,
                                                SellerStatus::Afk => theme::STATUS_WARN,
                                                SellerStatus::Offline | SellerStatus::Unknown => {
                                                    theme::TEXT_MUTED
                                                }
                                            };
                                            let status_tip = if l.seller_status == SellerStatus::Offline
                                                && l.buyout_kind == BuyoutKind::InstantBuyout
                                            {
                                                "Offline (Instant Buyout available)".to_string()
                                            } else {
                                                format!("Seller: {}", l.seller_status.label())
                                            };
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 4.0;
                                                let (dot_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(7.0, 7.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().circle_filled(
                                                    dot_rect.center(),
                                                    3.0,
                                                    dot_col,
                                                );
                                                ui.label(RichText::new(age_txt).color(if is_stale {
                                                    theme::STATUS_WARN
                                                } else {
                                                    theme::TEXT_MUTED
                                                }));
                                            })
                                            .response
                                            .on_hover_text(status_tip);
                                            ui.end_row();
                                        }
                                    });
                                    });
                                ui.add_space(3.0);
                                ui.label(
                                    RichText::new("Tip: click the eye icon next to any item to compare side-by-side.")
                                        .size(theme::FONT_XS)
                                        .color(theme::TEXT_MUTED),
                                );
                            });
                        }
                    }
                } else {
                    theme::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            icons::draw_item_icon(
                                ui,
                                exalt_icon,
                                44.0,
                                theme::GOLD_DIM,
                                "E",
                            );
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Ready to price-check")
                                        .size(15.5)
                                        .strong()
                                        .color(theme::GOLD),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "Hover an item in PoE2 and press {} for an instant estimate.",
                                        self.config.hotkey
                                    ))
                                    .color(theme::TEXT_SECONDARY),
                                );
                            });
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            theme::meta_pill(ui, &self.config.hotkey, theme::GOLD);
                            theme::meta_pill(
                                ui,
                                &format!("Tray: {}", self.config.toggle_overlay_hotkey),
                                theme::TEXT_SECONDARY,
                            );
                            theme::meta_pill(
                                ui,
                                &format!("Capture: {}", self.config.capture_toggle_hotkey),
                                theme::TEXT_SECONDARY,
                            );
                        });
                    });
                }

                ui.add_space(8.0);
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::CollapsingHeader::new(
                        RichText::new("Paste item text")
                            .strong()
                            .color(theme::TEXT_SECONDARY),
                    )
                    .default_open(self.current_item.is_none())
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.paste_buffer)
                                .desired_rows(5)
                                .desired_width(f32::INFINITY)
                                .hint_text("Item Class: ...\nRarity: ..."),
                        );
                        if let Some(err) = &self.paste_error {
                            ui.label(RichText::new(err).color(theme::STATUS_BAD));
                        }
                        ui.add_space(4.0);
                        if ui.add(theme::primary_btn("Check Item")).clicked() {
                            let bases = self.current_engine().base_types();
                            match parse_item_text_with_bases(&self.paste_buffer, &bases) {
                                Ok(item) => {
                                    self.start_price_check(
                                        item,
                                        SearchMode::Standard,
                                        None,
                                        ctx,
                                        true,
                                        false,
                                    );
                                }
                                Err(err) => {
                                    self.paste_error = Some(err.to_string());
                                }
                            }
                        }
                    });
                });
            });
    }

    fn render_session_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let total_quick: f64 = self
            .session_items
            .iter()
            .filter_map(|e| e.quick_sell_ex)
            .sum();
        let total_list: f64 = self
            .session_items
            .iter()
            .filter_map(|e| e.list_price_ex)
            .sum();
        let mut n_vendor = 0usize;
        let mut n_narrow = 0usize;
        let mut n_list = 0usize;
        let mut n_uncertain = 0usize;
        for e in &self.session_items {
            if e.recommendation.contains("Vendor") {
                n_vendor += 1;
            } else if e.recommendation.contains("Narrow") {
                n_narrow += 1;
            } else if e.recommendation.contains("uncertain") {
                n_uncertain += 1;
            } else if e.list_price_ex.is_some() {
                n_list += 1;
            }
        }

        theme::card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut cap_on = self.capture_enabled.load(Ordering::Relaxed);
            ui.horizontal(|ui| {
                let cap_btn = if cap_on {
                    theme::primary_btn("● Capture ON")
                } else {
                    theme::secondary_btn("○ Capture OFF")
                };
                if ui.add(cap_btn).clicked() {
                    cap_on = !cap_on;
                    self.capture_enabled.store(cap_on, Ordering::Relaxed);
                }
                ui.label(
                    RichText::new(format!(
                        "{} to toggle • Ctrl+Alt+C in-game",
                        self.config.capture_toggle_hotkey
                    ))
                    .size(theme::FONT_SM)
                    .color(theme::TEXT_MUTED),
                );
            });

            ui.add_space(6.0);
            let list_tot_tip =
                format_price_tooltip(total_list, self.divine_in_ex, self.chaos_in_ex);
            let quick_tot_tip =
                format_price_tooltip(total_quick, self.divine_in_ex, self.chaos_in_ex);
            ui.columns(2, |cols| {
                kpi_mini_tile(
                    &mut cols[0],
                    "TOTAL LIST VALUE",
                    &format_price_market(total_list, self.divine_in_ex, self.chaos_in_ex),
                    theme::GOLD,
                    theme::GOLD_BG,
                    theme::GOLD_DIM,
                    (!list_tot_tip.is_empty()).then_some(list_tot_tip.as_str()),
                );
                kpi_mini_tile(
                    &mut cols[1],
                    "QUICK SELL TOTAL",
                    &format_price_short_market(total_quick, self.divine_in_ex, self.chaos_in_ex),
                    theme::TEXT_PRIMARY,
                    theme::BG_ELEVATED,
                    theme::BORDER,
                    (!quick_tot_tip.is_empty()).then_some(quick_tot_tip.as_str()),
                );
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                theme::meta_pill(ui, &format!("Narrow {}", n_narrow), theme::STATUS_GOOD);
                theme::meta_pill(ui, &format!("List {}", n_list), theme::GOLD);
                theme::meta_pill(ui, &format!("Vendor {}", n_vendor), theme::STATUS_BAD);
                theme::meta_pill(ui, &format!("? {}", n_uncertain), theme::STATUS_WARN);
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add(theme::secondary_btn("Export CSV")).clicked() {
                    self.export_session_csv();
                }
                if ui.add(theme::danger_btn("Clear")).clicked() {
                    self.session_items.clear();
                    self.last_export_msg = None;
                }
            });
            if let Some(msg) = &self.last_export_msg {
                ui.label(
                    RichText::new(msg)
                        .size(theme::FONT_SM)
                        .color(theme::STATUS_GOOD),
                );
            }
        });

        ui.add_space(8.0);

        let mut order: Vec<usize> = (0..self.session_items.len()).collect();
        order.sort_by(|&a, &b| {
            let pa = self.session_items[a].list_price_ex.unwrap_or(-1.0);
            let pb = self.session_items[b].list_price_ex.unwrap_or(-1.0);
            pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
        });

        // Pre-resolve icons for visible session rows cleanly before borrowing immutably.
        let mut row_icons: Vec<Option<egui::TextureId>> = Vec::with_capacity(order.len());
        let snapshots: Vec<(ParsedItem, Option<String>)> = order
            .iter()
            .map(|&idx| {
                let e = &self.session_items[idx];
                (e.item.clone(), e.icon_url.clone())
            })
            .collect();
        for (it, url) in &snapshots {
            row_icons.push(self.resolve_item_icon(it, url.as_deref(), ctx));
        }

        let mut run_narrow_for: Option<ParsedItem> = None;
        let mut remove_idx: Option<usize> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if order.is_empty() {
                    theme::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(
                                "No items yet. Turn Capture ON or press Alt+E on an item.",
                            )
                            .color(theme::TEXT_MUTED),
                        );
                    });
                    return;
                }
                for (pos, idx) in order.into_iter().enumerate() {
                    let e = &self.session_items[idx];
                    let r_col = theme::rarity_color(e.item.rarity);
                    let tex = row_icons[pos];
                    theme::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            icons::draw_item_icon(
                                ui,
                                tex,
                                36.0,
                                r_col.gamma_multiply(0.45),
                                &e.item.base_type,
                            );
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(e.item.display_name()).strong().color(r_col),
                                );
                                let price_str = e
                                    .list_price_ex
                                    .map(|v| {
                                        format_price_short_market(
                                            v,
                                            self.divine_in_ex,
                                            self.chaos_in_ex,
                                        )
                                    })
                                    .unwrap_or_else(|| "—".to_string());
                                ui.horizontal_wrapped(|ui| {
                                    theme::meta_pill(ui, &price_str, theme::GOLD);
                                    match &e.status {
                                        SessionItemStatus::Pending => {
                                            theme::meta_pill(ui, "Pending", theme::TEXT_MUTED);
                                        }
                                        SessionItemStatus::Pricing => {
                                            theme::meta_pill(
                                                ui,
                                                "Refining...",
                                                theme::TEXT_SECONDARY,
                                            );
                                        }
                                        SessionItemStatus::Error(err) => {
                                            theme::meta_pill(
                                                ui,
                                                &truncate_str(err, 22),
                                                theme::STATUS_BAD,
                                            );
                                        }
                                        SessionItemStatus::Done => {
                                            theme::meta_pill(
                                                ui,
                                                e.confidence.label(),
                                                theme::confidence_color(e.confidence),
                                            );
                                            ui.label(
                                                RichText::new(&e.recommendation)
                                                    .size(theme::FONT_SM)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                        }
                                    }
                                });
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.add(theme::danger_btn("x")).clicked() {
                                        remove_idx = Some(idx);
                                    }
                                    if ui.add(theme::secondary_btn("Narrow")).clicked() {
                                        run_narrow_for = Some(e.item.clone());
                                    }
                                },
                            );
                        });
                    });
                    ui.add_space(5.0);
                }
            });

        if let Some(idx) = remove_idx {
            self.session_items.remove(idx);
        }
        if let Some(item) = run_narrow_for {
            self.start_price_check(item, SearchMode::Narrow, None, ctx, false, true);
        }
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Card 1: League & Market
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("League & Market").strong().color(theme::GOLD));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("League:");
                        egui::ComboBox::from_id_salt("league_combo")
                            .selected_text(&self.config.league)
                            .show_ui(ui, |ui| {
                                for l in &self.available_leagues {
                                    ui.selectable_value(&mut self.config.league, l.clone(), l);
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Listing status:");
                        egui::ComboBox::from_id_salt("status_combo")
                            .selected_text(&self.config.listing_status)
                            .show_ui(ui, |ui| {
                                for opt in ["securable", "available", "online", "any"] {
                                    ui.selectable_value(
                                        &mut self.config.listing_status,
                                        opt.to_string(),
                                        opt,
                                    );
                                }
                            });
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let signed_in = self.config.session().is_some();
                        ui.label("GGG Account:");
                        if signed_in {
                            theme::meta_pill(ui, "Signed in (Account limits)", theme::STATUS_GOOD);
                        } else {
                            theme::meta_pill(ui, "Not signed in (Strict IP limits)", theme::STATUS_WARN);
                        }
                        let btn_lbl = if self.login_task.is_some() {
                            "Waiting for login…"
                        } else if signed_in {
                            "Re-Login"
                        } else {
                            "Login to Path of Exile"
                        };
                        if ui
                            .add_enabled(!self.login_task.is_some(), theme::primary_btn(btn_lbl))
                            .clicked()
                        {
                            self.start_ggg_login(ctx.clone());
                        }
                        if (self.config.has_saved_session() || self.login_task.is_some() || self.sign_out_pending)
                            && ui.add(theme::danger_btn("Sign Out")).clicked()
                        {
                            self.sign_out();
                        }
                        if self.login_task.is_some() {
                            ui.spinner();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Manual POESESSID:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.manual_session)
                                .password(true)
                                .desired_width(220.0)
                                .hint_text("Fallback if browser login unavailable"),
                        );
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.add(theme::secondary_btn("Refresh Prices")).clicked() {
                            self.trigger_market_refresh(true, ctx.clone());
                        }
                        if ui
                            .add_enabled(
                                !self.trends_syncing,
                                theme::secondary_btn("Sync Market Trends"),
                            )
                            .clicked()
                        {
                            self.trigger_sync_trends(ctx.clone());
                        }
                        if self.market_refreshing || self.trends_syncing {
                            ui.spinner();
                        }
                    });
                    ui.collapsing("Equipped item samples", |ui| {
                        ui.label("Optional: add anonymized rare equipment from real builds in your current league. Keep account and character names out of the file.");
                        ui.monospace(app_data_dir().join("cache").join("equipped_samples.json").display().to_string());
                        ui.label("Use a JSON object with league (your exact league name), sampled_at (UTC ISO 8601), and items (an array of item clipboard texts). Use samples less than seven days old and at least eight distinct items per slot.");
                        if ui.add(theme::secondary_btn("Reload equipped samples")).clicked() {
                            let engine = self.current_engine();
                            let tx = self.tx.clone();
                            let ctx = ctx.clone();
                            self.rt.spawn(async move {
                                let message = match engine.reload_equipped_samples().await {
                                    Ok(0) => "No equipped slots met the import requirements".to_string(),
                                    Ok(count) => format!("Loaded {count} equipped samples from qualified slots"),
                                    Err(error) => format!("Equipment reload failed: {error}"),
                                };
                                let _ = tx.send(AppEvent::Toast(message));
                                ctx.request_repaint();
                            });
                        }
                    });
                });

                ui.add_space(8.0);

                // Card 1.5: Layout & Display
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Layout & Display").strong().color(theme::GOLD));
                    ui.add_space(4.0);
                    let mut size_changed = false;
                    let mut panel_changed = false;

                    if ui
                        .add(
                            egui::Slider::new(&mut self.config.ui_scale, 0.75..=1.35)
                                .step_by(0.05)
                                .suffix("x")
                                .text("UI Scale"),
                        )
                        .changed()
                    {
                        ctx.set_zoom_factor(self.config.ui_scale.clamp(0.75, 1.35));
                    }
                    if ui
                        .add(
                            egui::Slider::new(&mut self.config.overlay_width, 480.0..=1400.0)
                                .step_by(10.0)
                                .suffix(" pt")
                                .text("Overlay Width"),
                        )
                        .changed()
                    {
                        size_changed = true;
                    }
                    if ui
                        .add(
                            egui::Slider::new(&mut self.config.overlay_height, 380.0..=1050.0)
                                .step_by(10.0)
                                .suffix(" pt")
                                .text("Overlay Height"),
                        )
                        .changed()
                    {
                        size_changed = true;
                    }
                    if ui
                        .add(
                            egui::Slider::new(&mut self.config.history_width, 140.0..=400.0)
                                .step_by(5.0)
                                .suffix(" pt")
                                .text("History Panel Width"),
                        )
                        .changed()
                    {
                        panel_changed = true;
                    }
                    if ui
                        .add(
                            egui::Slider::new(&mut self.config.compare_width, 340.0..=720.0)
                                .step_by(10.0)
                                .suffix(" pt")
                                .text("Compare Panel Width"),
                        )
                        .changed()
                    {
                        panel_changed = true;
                    }
                    if ui
                        .checkbox(
                            &mut self.config.show_history_panel,
                            "Show History sidebar on Item tab",
                        )
                        .changed()
                    {
                        let _ = self.config.save();
                    }

                    if size_changed {
                        let lw = self.config.overlay_width.round() as i32;
                        let lh = self.config.overlay_height.round() as i32;
                        win::set_overlay_size_logical(lw, lh);
                        let hwnd = win::ensure_hwnd(&self.hwnd);
                        if hwnd != 0 && win::is_window_visible(hwnd) && !self.expanded_for_compare {
                            let dpi = win::window_dpi_scale(hwnd);
                            let pw = (lw as f32 * dpi).round() as i32;
                            let ph = (lh as f32 * dpi).round() as i32;
                            win::resize_overlay_keep_pos(hwnd, pw, ph);
                            self.last_saved_win_px = (pw, ph);
                        }
                    }
                    if panel_changed {
                        self.layout_gen = self.layout_gen.wrapping_add(1);
                    }

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::secondary_btn("Reset Layout")).clicked() {
                            self.config.overlay_width = win::OVERLAY_WIDTH as f32;
                            self.config.overlay_height = win::OVERLAY_HEIGHT as f32;
                            self.config.history_width = 220.0;
                            self.config.compare_width = win::COMPARE_PANEL_WIDTH as f32;
                            self.config.ui_scale = 1.0;
                            self.config.show_history_panel = true;
                            ctx.set_zoom_factor(1.0);
                            win::set_overlay_size_logical(win::OVERLAY_WIDTH, win::OVERLAY_HEIGHT);
                            let hwnd = win::ensure_hwnd(&self.hwnd);
                            if hwnd != 0 && win::is_window_visible(hwnd) {
                                let dpi = win::window_dpi_scale(hwnd);
                                let pw = (win::OVERLAY_WIDTH as f32 * dpi).round() as i32;
                                let ph = (win::OVERLAY_HEIGHT as f32 * dpi).round() as i32;
                                win::resize_overlay_keep_pos(hwnd, pw, ph);
                                self.last_saved_win_px = (pw, ph);
                            }
                            self.layout_gen = self.layout_gen.wrapping_add(1);
                            let _ = self.config.save();
                            self.settings_msg = Some("Layout reset.".to_string());
                        }
                        ui.label(
                            RichText::new("Tip: drag any window edge/corner or panel divider.")
                                .size(theme::FONT_XS)
                                .color(theme::TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(8.0);

                // Card 2: Hotkeys
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Hotkeys").strong().color(theme::GOLD));
                        ui.label(
                            RichText::new("(restart to apply)")
                                .size(theme::FONT_SM)
                                .color(theme::TEXT_MUTED),
                        );
                    });
                    ui.add_space(4.0);
                    egui::Grid::new("hotkeys_grid")
                        .num_columns(2)
                        .spacing([12.0, 5.0])
                        .show(ui, |ui| {
                            ui.label("Price check:");
                            ui.text_edit_singleline(&mut self.config.hotkey);
                            ui.end_row();
                            ui.label("Show/hide overlay:");
                            ui.text_edit_singleline(&mut self.config.toggle_overlay_hotkey);
                            ui.end_row();
                            ui.label("Capture toggle:");
                            ui.text_edit_singleline(&mut self.config.capture_toggle_hotkey);
                            ui.end_row();
                        });
                });

                ui.add_space(8.0);

                // Card 3: Search & Automation
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Search & Automation")
                            .strong()
                            .color(theme::GOLD),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Slider::new(&mut self.config.broad_pct, 40.0..=95.0)
                            .text("Broad mod %"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.config.standard_pct, 50.0..=100.0)
                            .text("Standard mod %"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.config.narrow_pct, 60.0..=100.0)
                            .text("Narrow mod %"),
                    );
                    ui.horizontal(|ui| {
                        ui.label("Vendor threshold (ex):");
                        ui.add(
                            egui::DragValue::new(&mut self.config.vendor_threshold_ex)
                                .speed(0.1)
                                .range(0.0..=50.0),
                        );
                        ui.add_space(8.0);
                        ui.label("Narrow (ex):");
                        ui.add(
                            egui::DragValue::new(&mut self.config.narrow_threshold_ex)
                                .speed(0.5)
                                .range(0.0..=500.0),
                        );
                    });
                    ui.add_space(4.0);
                    ui.checkbox(
                        &mut self.config.auto_live_search,
                        "Auto-refine instant estimate with live Trade API",
                    );
                    ui.checkbox(
                        &mut self.config.smart_live_refine,
                        "Smart skip live query on confident local / vendor hits",
                    );
                    if ui
                        .checkbox(
                            &mut self.config.background_harvest,
                            "Background buyout collector (~1 query / 45s when signed in & idle)",
                        )
                        .changed()
                    {
                        self.background_harvest
                            .store(self.config.background_harvest, Ordering::Relaxed);
                    }
                    ui.checkbox(
                        &mut self.config.restore_clipboard,
                        "Restore clipboard after Alt+E",
                    );
                    if ui
                        .checkbox(
                            &mut self.config.hide_on_focus_loss,
                            "Hide overlay to tray when clicking outside / focus loss",
                        )
                        .changed()
                    {
                        self.hide_on_focus_loss
                            .store(self.config.hide_on_focus_loss, Ordering::Relaxed);
                    }
                    ui.checkbox(
                        &mut self.config.auto_price_session,
                        "Auto-price session items",
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::primary_btn("Save Settings")).clicked() {
                            let saved = if self.manual_session.trim().is_empty() {
                                self.config.save()
                            } else {
                                let sid = std::mem::take(&mut self.manual_session);
                                let result = self.save_session(&sid);
                                if result.is_ok() {
                                    self.cancel_ggg_login();
                                } else {
                                    self.manual_session = sid;
                                }
                                result
                            };
                            match saved {
                                Ok(()) => {
                                    self.rebuild_engine_with_config();
                                    self.settings_msg = Some("Settings saved.".to_string());
                                }
                                Err(e) => {
                                    self.settings_msg = Some(format!("Save error: {}", e));
                                }
                            }
                        }
                        if let Some(msg) = &self.settings_msg {
                            ui.label(
                                RichText::new(msg)
                                    .size(theme::FONT_SM)
                                    .color(theme::STATUS_GOOD),
                            );
                        }
                    });
                });

                ui.add_space(8.0);

                // Card 4: Status
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Status").strong().color(theme::GOLD));
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new("Renderer: Software GDI (G-Sync safe)")
                            .size(theme::FONT_SM)
                            .color(theme::STATUS_GOOD),
                    );
                    ui.label(
                        RichText::new(format!(
                            "Stats index: {} (O(1))  •  Trend DB: {} listings",
                            self.stats_count, self.obs_count
                        ))
                        .size(theme::FONT_SM)
                        .color(theme::TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(format!(
                            "poe.ninja: {} items  •  Divine: {}  •  Chaos: {}  •  {}",
                            self.ninja_count,
                            self.divine_in_ex
                                .map(|d| format!("{:.1} ex", d))
                                .unwrap_or_else(|| "—".to_string()),
                            self.chaos_in_ex
                                .map(|c| format!("{:.1} ex", c))
                                .unwrap_or_else(|| "—".to_string()),
                            self.ninja_last_update
                        ))
                        .size(theme::FONT_SM)
                        .color(theme::TEXT_MUTED),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Set PoE2 to Windowed Fullscreen.")
                                .size(theme::FONT_SM)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(theme::danger_btn("Quit")).clicked() {
                                tray::remove_tray_icon();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    });
                });
            });
    }
    fn render_footer_bar(&mut self, ctx: &egui::Context) {
        let (s_status, f_status) = self.current_engine().rate_limit_status();
        let (pill_txt, pill_col, need_tick) = match (s_status, f_status) {
            (
                RateLimitStatus::RateLimited {
                    retry_after_secs: a,
                },
                RateLimitStatus::RateLimited {
                    retry_after_secs: b,
                },
            ) => (
                format!("Rate Limited ({}s)", a.max(b)),
                theme::STATUS_BAD,
                true,
            ),
            (RateLimitStatus::RateLimited { retry_after_secs }, _)
            | (_, RateLimitStatus::RateLimited { retry_after_secs }) => (
                format!("Rate Limited ({}s)", retry_after_secs),
                theme::STATUS_BAD,
                true,
            ),
            (
                RateLimitStatus::Throttled { wait_secs: a },
                RateLimitStatus::Throttled { wait_secs: b },
            ) => (
                format!("Throttled (waiting {}s)", a.max(b)),
                theme::STATUS_WARN,
                true,
            ),
            (RateLimitStatus::Throttled { wait_secs }, _)
            | (_, RateLimitStatus::Throttled { wait_secs }) => (
                format!("Throttled (waiting {}s)", wait_secs),
                theme::STATUS_WARN,
                true,
            ),
            _ => ("API Ready".to_string(), theme::STATUS_GOOD, false),
        };
        if need_tick {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        let fmt_tok = |st: RateLimitStatus| match st {
            RateLimitStatus::Ready {
                spare_tokens,
                max_tokens,
            } => {
                format!("{}/{} safe tokens", spare_tokens, max_tokens)
            }
            RateLimitStatus::Throttled { wait_secs } => format!("waiting {}s", wait_secs),
            RateLimitStatus::RateLimited { retry_after_secs } => {
                format!("429 locked {}s", retry_after_secs)
            }
        };
        let (s_dbg, f_dbg) = self.current_engine().trade.rate_limit_debug_summary();
        let tip = format!(
            "Search: {} [{}]  |  Fetch: {} [{}]",
            fmt_tok(s_status),
            s_dbg,
            fmt_tok(f_status),
            f_dbg
        );

        egui::TopBottomPanel::bottom("status_footer")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.horizontal(|ui| {
                        theme::meta_pill(ui, &pill_txt, pill_col);
                    })
                    .response
                    .on_hover_text(tip);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new("Esc: hide to tray")
                                    .size(theme::FONT_XS)
                                    .color(theme::TEXT_MUTED),
                            )
                            .selectable(false),
                        );
                    });
                });
            });
    }
}

impl egui_software_backend::App for OverlayApp {
    fn update(
        &mut self,
        ctx: &egui::Context,
        _backend: &mut egui_software_backend::SoftwareBackend,
    ) {
        let _ = win::ensure_hwnd(&self.hwnd);
        self.icon_cache.begin_frame();
        self.icon_cache.poll(ctx);
        self.drain_events(ctx);

        // Interest-gated periodic poe.ninja refresh (every 31m when user checked in last 20m).
        if !self.market_refreshing
            && self.last_activity_at.elapsed() < Duration::from_secs(20 * 60)
            && self.last_ninja_refresh_at.elapsed() >= Duration::from_secs(31 * 60)
        {
            self.last_ninja_refresh_at = Instant::now();
            self.trigger_market_refresh(false, ctx.clone());
        }

        if self.active_tab == Tab::Item
            && self.local_filter_dirty
            && !self.loading
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Enter))
        {
            if let Some(item) = self.current_item.clone() {
                let ov = self.editable_filters.clone();
                self.start_price_check(item, self.current_mode, Some(ov), ctx, false, true);
            }
        }

        if ctx.input(|i| i.viewport().minimized == Some(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.hide_window(true);
            return;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.hide_window(true);
            return;
        }

        let is_focused = ctx.input(|i| i.viewport().focused).unwrap_or(false);
        if self.config.hide_on_focus_loss
            && !self.pinned
            && self.was_focused
            && !is_focused
            && win::ms_since_shown() >= 300
        {
            self.hide_window(false);
            return;
        }
        self.was_focused = is_focused;

        let exalt_icon = self.resolve_named_icon("Exalted Orb", None, false, ctx);
        let chaos_icon = self.resolve_named_icon("Chaos Orb", None, false, ctx);
        let divine_icon = self.resolve_named_icon("Divine Orb", None, false, ctx);

        let active_compare: Option<(ParsedItem, poe2_price_core::Listing, Option<f64>)> =
            if self.active_tab == Tab::Item {
                match (
                    self.selected_listing_idx,
                    self.current_item.as_ref(),
                    self.current_result.as_ref(),
                ) {
                    (Some(idx), Some(item), Some(res)) => res
                        .listings
                        .get(idx)
                        .cloned()
                        .map(|l| (item.clone(), l, res.divine_in_ex)),
                    _ => None,
                }
            } else {
                None
            };
        self.handle_borderless_window_resize(ctx);
        self.sync_user_window_resize(ctx);
        self.sync_compare_window_width(ctx, active_compare.is_some());

        self.render_top_bar(ctx, divine_icon);
        self.render_footer_bar(ctx);
        if let Some((user_item, listing, div_ex)) = active_compare {
            self.render_compare_sidebar(ctx, &user_item, &listing, div_ex);
        }
        if self.active_tab == Tab::Item && self.config.show_history_panel {
            self.render_history_sidebar(ctx);
        }

        let central_frame = egui::Frame::new()
            .fill(theme::BG_DARK)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
            .inner_margin(Margin::same(10));

        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ctx, |ui| {
                if let Some((msg, until)) = &self.toast {
                    if Instant::now() < *until {
                        egui::Frame::new()
                            .fill(theme::BG_ELEVATED)
                            .stroke(Stroke::new(1.0_f32, theme::GOLD_DIM))
                            .corner_radius(CornerRadius::same(5))
                            .inner_margin(Margin::symmetric(9, 5))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(msg)
                                        .size(theme::FONT_SM)
                                        .color(theme::TEXT_PRIMARY),
                                );
                            });
                        ui.add_space(6.0);
                    } else {
                        self.toast = None;
                    }
                }

                match self.active_tab {
                    Tab::Item => self.render_item_tab(ui, ctx, exalt_icon, chaos_icon, divine_icon),
                    Tab::Session => self.render_session_tab(ui, ctx),
                    Tab::Settings => self.render_settings_tab(ui, ctx),
                }
            });
        theme::paint_gothic_window_frame(ctx);
    }

    fn on_exit(&mut self, _ctx: &egui::Context) {
        tray::remove_tray_icon();
    }
}

fn short_currency(c: &str) -> &str {
    match c {
        "exalted" => "ex",
        "divine" => "div",
        "chaos" => "c",
        "alch" => "alch",
        "regal" => "reg",
        "vaal" => "vaal",
        "mirror" => "mir",
        other => other,
    }
}

fn draw_close_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(rect, CornerRadius::same(3), theme::BG_ELEVATED);
        }
        let col = if resp.hovered() {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_MUTED
        };
        let c = rect.center();
        let d = 3.8_f32;
        let st = Stroke::new(1.4_f32, col);
        p.line_segment(
            [egui::pos2(c.x - d, c.y - d), egui::pos2(c.x + d, c.y + d)],
            st,
        );
        p.line_segment(
            [egui::pos2(c.x - d, c.y + d), egui::pos2(c.x + d, c.y - d)],
            st,
        );
    }
    resp
}

fn draw_eye_button(ui: &mut egui::Ui, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 16.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = if active {
            theme::GOLD_BG
        } else if resp.hovered() {
            theme::BG_ELEVATED
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            p.rect_filled(rect, CornerRadius::same(3), bg);
        }
        let col = if active || resp.hovered() {
            theme::GOLD
        } else {
            theme::TEXT_MUTED
        };
        let c = rect.center();
        let steps = 8;
        let mut top = Vec::with_capacity(steps + 1);
        let mut bot = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let u = -1.0 + 2.0 * (i as f32 / steps as f32);
            let x = c.x + u * 7.0;
            let dy = (1.0 - u * u) * 4.2;
            top.push(egui::pos2(x, c.y - dy));
            bot.push(egui::pos2(x, c.y + dy));
        }
        let lid_stroke = Stroke::new(1.4_f32, col);
        p.add(egui::Shape::line(top, lid_stroke));
        p.add(egui::Shape::line(bot, lid_stroke));
        p.circle_stroke(c, 2.7, Stroke::new(1.2_f32, col));
        p.circle_filled(c, 1.2, col);
    }
    resp
}

fn format_compact_meta(
    ilvl: Option<u32>,
    ilvl_delta: Option<i32>,
    quality: Option<u32>,
    sockets: u32,
) -> String {
    let mut parts = Vec::with_capacity(3);
    let ilvl_val = ilvl.unwrap_or(0);
    match ilvl_delta {
        Some(d) if d != 0 => parts.push(format!("iLvl {} ({:+})", ilvl_val, d)),
        _ => parts.push(format!("iLvl {}", ilvl_val)),
    }
    if let Some(q) = quality.filter(|&v| v > 0) {
        parts.push(format!("Q+{}%", q));
    }
    if sockets > 0 {
        parts.push(format!("{} sock", sockets));
    }
    parts.join(" · ")
}

#[derive(Debug, Clone)]
struct CompareMod {
    text: String,
    color: Color32,
    template: String,
    family: &'static str,
    val: Option<f64>,
    affix_tag: Option<String>,
}

fn mod_template_and_val(text: &str) -> (String, Option<f64>) {
    let mut tpl = String::with_capacity(text.len());
    let mut nums = Vec::new();
    let mut in_num = false;
    let mut buf = String::new();
    for ch in text.trim().trim_start_matches('+').chars() {
        if ch.is_ascii_digit() || (in_num && ch == '.') {
            in_num = true;
            buf.push(ch);
        } else {
            if in_num {
                if let Ok(v) = buf.parse::<f64>() {
                    nums.push(v);
                }
                buf.clear();
                tpl.push('#');
                in_num = false;
            }
            tpl.push(ch.to_ascii_lowercase());
        }
    }
    if in_num {
        if let Ok(v) = buf.parse::<f64>() {
            nums.push(v);
        }
        tpl.push('#');
    }
    let val = if tpl.starts_with("adds ") && nums.len() >= 2 {
        Some((nums[0] + nums[1]) / 2.0)
    } else {
        nums.first().copied()
    };
    (tpl, val)
}

fn mod_family(tpl: &str) -> &'static str {
    if tpl.contains("chaos resistance") {
        "chaos_res"
    } else if tpl.contains("elemental resistance")
        || tpl.contains("fire resistance")
        || tpl.contains("cold resistance")
        || tpl.contains("lightning resistance")
    {
        "ele_res"
    } else if tpl.contains("to maximum life") {
        "life"
    } else if tpl.contains("to maximum mana") {
        "mana"
    } else if tpl.contains("energy shield") {
        "es"
    } else if tpl.contains("to armour")
        || tpl.contains("to evasion rating")
        || tpl.contains("increased armour")
        || tpl.contains("increased evasion")
    {
        "armour_ev"
    } else if tpl.contains("damage to attacks") {
        "flat_atk"
    } else if tpl.starts_with("adds ") {
        "flat_dmg"
    } else if tpl.contains("movement speed")
        || tpl.contains("attack speed")
        || tpl.contains("cast speed")
    {
        "speed"
    } else if tpl.contains("critical") {
        "crit"
    } else if tpl.contains("to strength")
        || tpl.contains("to dexterity")
        || tpl.contains("to intelligence")
        || tpl.contains("to all attributes")
    {
        "attr"
    } else if tpl.contains("to level of ") {
        "skills"
    } else if tpl.contains("spirit") {
        "spirit"
    } else if tpl.contains("rarity of items found") {
        "rarity"
    } else {
        ""
    }
}

fn mk_compare_mod(text: String, color: Color32, affix_tag: Option<String>) -> CompareMod {
    let (template, val) = mod_template_and_val(&text);
    let family = mod_family(&template);
    CompareMod {
        text,
        color,
        template,
        family,
        val,
        affix_tag,
    }
}

fn align_compare_mods(
    left: Vec<CompareMod>,
    right: Vec<CompareMod>,
) -> Vec<(Option<CompareMod>, Option<CompareMod>, bool)> {
    let mut r_used = vec![false; right.len()];
    let mut l_paired: Vec<Option<(usize, bool)>> = vec![None; left.len()];

    // Pass 1: exact normalized template match.
    for (li, lm) in left.iter().enumerate() {
        if let Some(ri) = right
            .iter()
            .enumerate()
            .position(|(i, rm)| !r_used[i] && rm.template == lm.template)
        {
            r_used[ri] = true;
            l_paired[li] = Some((ri, true));
        }
    }
    // Pass 2: same stat family (e.g. Cold Res paired with Lightning Res).
    for (li, lm) in left.iter().enumerate() {
        if l_paired[li].is_some() || lm.family.is_empty() {
            continue;
        }
        if let Some(ri) = right
            .iter()
            .enumerate()
            .position(|(i, rm)| !r_used[i] && rm.family == lm.family)
        {
            r_used[ri] = true;
            l_paired[li] = Some((ri, false));
        }
    }

    let mut out = Vec::with_capacity(left.len() + right.len());
    let mut r_slots: Vec<Option<CompareMod>> = right.into_iter().map(Some).collect();
    for (li, lm) in left.into_iter().enumerate() {
        if let Some((ri, exact)) = l_paired[li] {
            out.push((Some(lm), r_slots[ri].take(), exact));
        } else {
            out.push((Some(lm), None, false));
        }
    }
    for rm in r_slots.into_iter().flatten() {
        out.push((None, Some(rm), false));
    }
    out
}

fn format_mod_delta(diff: f64) -> String {
    if (diff - diff.round()).abs() < 0.05 {
        format!("{:+.0}", diff)
    } else {
        format!("{:+.1}", diff)
    }
}

fn render_compare_columns(
    ui: &mut egui::Ui,
    user: &ParsedItem,
    user_tex: Option<egui::TextureId>,
    listing: &poe2_price_core::Listing,
    listing_tex: Option<egui::TextureId>,
    divine_in_ex: Option<f64>,
) {
    let s = &listing.item_summary;
    let user_col = theme::rarity_color(user.rarity);
    let mkt_col = theme::rarity_color(s.rarity);
    let user_title = user.display_name();
    let mkt_title = if !s.name.is_empty() && s.name != s.type_line {
        format!("{} — {}", s.name, s.type_line)
    } else {
        s.type_line.clone()
    };

    ui.spacing_mut().item_spacing.x = 8.0;
    ui.columns(2, |cols| {
        // Left: User item.
        let left_max = cols[0].available_width();
        cols[0].set_max_width(left_max);
        let left_card = egui::Frame::new()
            .fill(theme::BG_DARK)
            .stroke(Stroke::new(1.0_f32, theme::GOTHIC_LINE))
            .corner_radius(CornerRadius::same(2))
            .inner_margin(Margin::same(8))
            .show(&mut cols[0], |ui| {
                let inner_w = ui.available_width();
                ui.set_width(inner_w);
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 3.0);
                    ui.label(
                        RichText::new("YOUR ITEM")
                            .size(9.5)
                            .strong()
                            .color(theme::TEXT_MUTED),
                    );
                    theme::meta_pill(ui, rarity_label(user.rarity), user_col);
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    icons::draw_item_icon(
                        ui,
                        user_tex,
                        34.0,
                        user_col.gamma_multiply(0.5),
                        &user.base_type,
                    );
                    ui.vertical(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&user_title)
                                    .size(theme::FONT_SM)
                                    .strong()
                                    .color(user_col),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&user_title);
                        ui.label(
                            RichText::new(format_compact_meta(
                                user.ilvl,
                                None,
                                user.quality,
                                user.sockets,
                            ))
                            .size(theme::FONT_XS)
                            .color(theme::TEXT_SECONDARY),
                        );
                    });
                });
                theme::gothic_divider(ui);
                if let Some(ref wp) = user.weapon_props {
                    if let Some(dps) = wp.dps() {
                        ui.label(
                            RichText::new(format!(
                                "DPS {:.0} (p {:.0} / e {:.0})",
                                dps,
                                wp.pdps().unwrap_or(0.0),
                                wp.edps().unwrap_or(0.0)
                            ))
                            .size(theme::FONT_SM)
                            .color(theme::GOLD),
                        );
                    }
                }
                if let Some(ref ap) = user.armour_props {
                    let mut parts = Vec::new();
                    if let Some(v) = ap.armour {
                        parts.push(format!("AR {:.0}", v));
                    }
                    if let Some(v) = ap.evasion {
                        parts.push(format!("EV {:.0}", v));
                    }
                    if let Some(v) = ap.energy_shield {
                        parts.push(format!("ES {:.0}", v));
                    }
                    if !parts.is_empty() {
                        ui.label(
                            RichText::new(parts.join(" · "))
                                .size(theme::FONT_SM)
                                .color(theme::GOLD),
                        );
                    }
                }
            });
        theme::paint_gothic_card_ornaments(
            cols[0].painter(),
            left_card.response.rect,
            theme::GOTHIC_LINE,
        );

        // Right: Market listing.
        let right_max = cols[1].available_width();
        cols[1].set_max_width(right_max);
        let right_card = egui::Frame::new()
            .fill(theme::BG_DARK)
            .stroke(Stroke::new(1.0_f32, theme::GOLD_DIM))
            .corner_radius(CornerRadius::same(2))
            .inner_margin(Margin::same(8))
            .show(&mut cols[1], |ui| {
                let inner_w = ui.available_width();
                ui.set_width(inner_w);
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 3.0);
                    ui.label(
                        RichText::new("MARKET")
                            .size(9.5)
                            .strong()
                            .color(theme::GOLD),
                    );
                    theme::meta_pill(ui, listing.buyout_kind.label(), theme::STATUS_GOOD);
                    let mp = (listing.similarity_score * 100.0).round() as u32;
                    let mc = if mp >= 80 {
                        theme::STATUS_GOOD
                    } else if mp >= 55 {
                        theme::GOLD
                    } else {
                        theme::STATUS_WARN
                    };
                    theme::meta_pill(ui, &format!("Match {}%", mp), mc);
                });
                ui.add_space(2.0);
                let ilvl_delta = s.ilvl.unwrap_or(0) as i32 - user.ilvl.unwrap_or(0) as i32;
                ui.horizontal(|ui| {
                    icons::draw_item_icon(
                        ui,
                        listing_tex,
                        34.0,
                        mkt_col.gamma_multiply(0.5),
                        &s.type_line,
                    );
                    ui.vertical(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&mkt_title)
                                    .size(theme::FONT_SM)
                                    .strong()
                                    .color(mkt_col),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&mkt_title);
                        ui.label(
                            RichText::new(format!(
                                "{} {} ({})",
                                listing.price_amount,
                                short_currency(&listing.currency),
                                format_age(listing.indexed)
                            ))
                            .size(theme::FONT_XS)
                            .color(theme::GOLD),
                        );
                        ui.label(
                            RichText::new(format_compact_meta(
                                s.ilvl,
                                Some(ilvl_delta),
                                s.quality,
                                s.sockets,
                            ))
                            .size(theme::FONT_XS)
                            .color(theme::TEXT_SECONDARY),
                        );
                        if let Some(ref diff) = listing.diff_summary {
                            ui.label(
                                RichText::new(format!("Diff: {}", diff))
                                    .size(theme::FONT_XS)
                                    .color(theme::TEXT_MUTED),
                            );
                        }
                    });
                });
                theme::gothic_divider(ui);
                if listing.socketable_value_ex >= 0.5 {
                    ui.label(
                        RichText::new(format!(
                            "Sockets: {} ({})",
                            s.socketed_items.join(", "),
                            format_price_short(listing.socketable_value_ex, divine_in_ex)
                        ))
                        .size(theme::FONT_XS)
                        .color(Color32::from_rgb(138, 198, 224)),
                    );
                }
                if let Some(dps) = s.dps {
                    let u_dps = user
                        .weapon_props
                        .as_ref()
                        .and_then(|w| w.dps())
                        .unwrap_or(0.0);
                    let diff = dps - u_dps;
                    let dc = if diff > 0.5 {
                        theme::STATUS_GOOD
                    } else if diff < -0.5 {
                        theme::STATUS_BAD
                    } else {
                        theme::GOLD
                    };
                    ui.label(
                        RichText::new(format!(
                            "DPS {:.0} ({:+.0}) (p {:.0} / e {:.0})",
                            dps,
                            diff,
                            s.pdps.unwrap_or(0.0),
                            s.edps.unwrap_or(0.0)
                        ))
                        .size(theme::FONT_SM)
                        .color(dc),
                    );
                }
                let mut def_parts = Vec::new();
                if let Some(v) = s.ar {
                    let d = v - user
                        .armour_props
                        .as_ref()
                        .and_then(|a| a.armour)
                        .unwrap_or(0.0);
                    def_parts.push(format!("AR {:.0} ({:+.0})", v, d));
                }
                if let Some(v) = s.ev {
                    let d = v - user
                        .armour_props
                        .as_ref()
                        .and_then(|a| a.evasion)
                        .unwrap_or(0.0);
                    def_parts.push(format!("EV {:.0} ({:+.0})", v, d));
                }
                if let Some(v) = s.es {
                    let d = v - user
                        .armour_props
                        .as_ref()
                        .and_then(|a| a.energy_shield)
                        .unwrap_or(0.0);
                    def_parts.push(format!("ES {:.0} ({:+.0})", v, d));
                }
                if !def_parts.is_empty() {
                    ui.label(
                        RichText::new(def_parts.join(" · "))
                            .size(theme::FONT_SM)
                            .color(theme::GOLD),
                    );
                }
            });
        theme::paint_gothic_card_ornaments(
            cols[1].painter(),
            right_card.response.rect,
            theme::GOTHIC_FILIGREE,
        );
    });

    // Build separated top (implicit/enchant/rune) and body (explicit/fractured/crafted) lists.
    let mut left_top = Vec::new();
    let mut left_body = Vec::new();
    for m in &user.mods {
        match m.kind {
            poe2_price_core::ModKind::Implicit => {
                left_top.push(mk_compare_mod(
                    m.text.replace('\n', " / "),
                    theme::TEXT_SECONDARY,
                    None,
                ));
            }
            poe2_price_core::ModKind::Enchant => {
                left_top.push(mk_compare_mod(
                    m.text.replace('\n', " / "),
                    theme::GOLD,
                    None,
                ));
            }
            poe2_price_core::ModKind::Rune => {
                left_top.push(mk_compare_mod(
                    m.text.replace('\n', " / "),
                    Color32::from_rgb(138, 198, 224),
                    None,
                ));
            }
            _ => {
                let tag = m.affix_tier_tag();
                for line in m.text.lines().map(str::trim).filter(|s| !s.is_empty()) {
                    left_body.push(mk_compare_mod(
                        line.to_string(),
                        theme::TEXT_PRIMARY,
                        tag.clone(),
                    ));
                }
            }
        }
    }

    let mut right_top = Vec::new();
    let mut right_body = Vec::new();
    let has_struct_top =
        !s.implicit_mods.is_empty() || !s.enchant_mods.is_empty() || !s.rune_mods.is_empty();
    let has_struct_body = !s.fractured_mods.is_empty() || !s.explicit_mods.is_empty();
    for m in &s.implicit_mods {
        right_top.push(mk_compare_mod(m.clone(), theme::TEXT_SECONDARY, None));
    }
    for m in &s.enchant_mods {
        right_top.push(mk_compare_mod(m.clone(), theme::GOLD, None));
    }
    for m in &s.rune_mods {
        right_top.push(mk_compare_mod(
            m.clone(),
            Color32::from_rgb(138, 198, 224),
            None,
        ));
    }
    for (i, m) in s.fractured_mods.iter().enumerate() {
        let tag = s.fractured_tiers.get(i).cloned().flatten();
        right_body.push(mk_compare_mod(m.clone(), theme::GOLD, tag));
    }
    for (i, m) in s.explicit_mods.iter().enumerate() {
        let tag = s.explicit_tiers.get(i).cloned().flatten();
        right_body.push(mk_compare_mod(m.clone(), theme::TEXT_SECONDARY, tag));
    }
    if !has_struct_top && !has_struct_body {
        for m in &s.mods {
            right_body.push(mk_compare_mod(m.clone(), theme::TEXT_SECONDARY, None));
        }
    }

    let top_rows = align_compare_mods(left_top, right_top);
    let body_rows = align_compare_mods(left_body, right_body);
    if top_rows.is_empty() && body_rows.is_empty() {
        return;
    }

    ui.add_space(6.0);
    theme::gothic_card(ui, theme::GOTHIC_LINE, |ui| {
        let inner_w = ui.available_width();
        ui.set_width(inner_w);
        ui.set_max_width(inner_w);

        let render_rows =
            |ui: &mut egui::Ui, rows: &[(Option<CompareMod>, Option<CompareMod>, bool)]| {
                for (row_idx, (lo, ro, exact)) in rows.iter().enumerate() {
                    let row_bg = if row_idx % 2 == 1 {
                        theme::BG_ELEVATED.gamma_multiply(0.55)
                    } else {
                        Color32::TRANSPARENT
                    };
                    egui::Frame::new()
                        .fill(row_bg)
                        .corner_radius(CornerRadius::same(2))
                        .inner_margin(Margin::symmetric(4, 3))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.columns(2, |cols| {
                                // Left: YOUR MOD
                                let l_avail = cols[0].available_width();
                                let l_col = match (lo, ro, *exact) {
                                    (Some(_), Some(_), true) => theme::TEXT_PRIMARY,
                                    (Some(l), Some(_), false) => l.color,
                                    (Some(l), None, _) => l.color.gamma_multiply(0.85),
                                    _ => theme::TEXT_MUTED,
                                };
                                if let Some(l) = lo {
                                    let tag_w = match l.affix_tag.as_deref() {
                                        Some(t) if t.len() > 3 => 46.0,
                                        Some(_) => 26.0,
                                        None => 0.0,
                                    };
                                    let txt_w = (l_avail - tag_w).max(40.0);
                                    cols[0].horizontal_top(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        if let Some(ref tag) = l.affix_tag {
                                            theme::affix_tier_mark(ui, tag);
                                        }
                                        let mut job = egui::text::LayoutJob::default();
                                        job.wrap.max_width = txt_w;
                                        job.append(
                                            &l.text,
                                            0.0,
                                            egui::TextFormat::simple(
                                                egui::FontId::proportional(theme::FONT_XS),
                                                l_col,
                                            ),
                                        );
                                        ui.label(job);
                                    });
                                } else {
                                    cols[0].label(
                                        RichText::new("—")
                                            .size(theme::FONT_XS)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }

                                // Right: MARKET MOD
                                let r_avail = cols[1].available_width();
                                if let Some(r) = ro {
                                    let delta = if *exact {
                                        lo.as_ref()
                                            .and_then(|l| l.val.zip(r.val))
                                            .map(|(lv, rv)| rv - lv)
                                            .filter(|d| d.abs() >= 0.5)
                                    } else {
                                        None
                                    };
                                    let r_col = if *exact { theme::TEXT_PRIMARY } else { r.color };
                                    let tag_w = match r.affix_tag.as_deref() {
                                        Some(t) if t.len() > 3 => 46.0,
                                        Some(_) => 26.0,
                                        None => 0.0,
                                    };
                                    let txt_w = (r_avail - tag_w).max(40.0);
                                    cols[1].horizontal_top(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        if let Some(ref tag) = r.affix_tag {
                                            theme::affix_tier_mark(ui, tag);
                                        }
                                        let mut job = egui::text::LayoutJob::default();
                                        job.wrap.max_width = txt_w;
                                        job.append(
                                            &r.text,
                                            0.0,
                                            egui::TextFormat::simple(
                                                egui::FontId::proportional(theme::FONT_XS),
                                                r_col,
                                            ),
                                        );
                                        if let Some(d) = delta {
                                            let dc = if d > 0.0 {
                                                theme::STATUS_GOOD
                                            } else {
                                                theme::STATUS_BAD
                                            };
                                            job.append(
                                                &format!("  {}", format_mod_delta(d)),
                                                0.0,
                                                egui::TextFormat::simple(
                                                    egui::FontId::proportional(theme::FONT_XS),
                                                    dc,
                                                ),
                                            );
                                        }
                                        ui.label(job);
                                    });
                                } else {
                                    cols[1].label(
                                        RichText::new("—")
                                            .size(theme::FONT_XS)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                            });
                        });
                }
            };

        // Header row padded identically to data rows for exact column alignment.
        egui::Frame::new()
            .inner_margin(Margin::symmetric(4, 2))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.columns(2, |cols| {
                    cols[0].label(
                        RichText::new("YOUR MODS")
                            .size(9.0)
                            .strong()
                            .color(theme::TEXT_MUTED),
                    );
                    cols[1].label(
                        RichText::new("MARKET MODS")
                            .size(9.0)
                            .strong()
                            .color(theme::GOLD),
                    );
                });
            });
        ui.add_space(2.0);
        if !top_rows.is_empty() {
            render_rows(ui, &top_rows);
        }
        if !top_rows.is_empty() && !body_rows.is_empty() {
            theme::gothic_divider(ui);
        }
        if !body_rows.is_empty() {
            render_rows(ui, &body_rows);
        }
    });
}

fn kpi_mini_tile(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    fg: Color32,
    bg: Color32,
    border: Color32,
    tooltip: Option<&str>,
) {
    let resp = egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let max_w = ui.available_width().max(40.0);
            ui.set_width(max_w);
            ui.set_max_width(max_w);
            ui.add(
                egui::Label::new(
                    RichText::new(label)
                        .size(9.5)
                        .color(theme::TEXT_MUTED)
                        .strong(),
                )
                .wrap(),
            );
            ui.add(egui::Label::new(RichText::new(value).size(14.0).strong().color(fg)).wrap());
        })
        .response;
    if let Some(tip) = tooltip {
        resp.on_hover_text(tip);
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn format_age(ts: Option<chrono::DateTime<chrono::Utc>>) -> String {
    let Some(t) = ts else {
        return "—".to_string();
    };
    let mins = chrono::Utc::now().signed_duration_since(t).num_minutes();
    if mins < 1 {
        "now".to_string()
    } else if mins < 60 {
        format!("{}m", mins)
    } else if mins < 48 * 60 {
        format!("{}h", mins / 60)
    } else {
        format!("{}d", mins / (24 * 60))
    }
}

fn draw_micro_link_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(theme::FONT_XS)
                .color(theme::TEXT_SECONDARY),
        )
        .fill(theme::BG_SLOT)
        .stroke(Stroke::new(1.0_f32, theme::BORDER))
        .corner_radius(CornerRadius::same(2))
        .min_size(egui::vec2(0.0, 17.0)),
    )
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            let hex = b"0123456789ABCDEF";
            out.push(hex[(b >> 4) as usize] as char);
            out.push(hex[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn draw_equip_toggle_pill(
    ui: &mut egui::Ui,
    text: &str,
    interactive: bool,
    active: bool,
) -> egui::Response {
    if !interactive {
        return ui
            .horizontal(|ui| {
                theme::meta_pill(ui, text, theme::STATUS_GOOD);
            })
            .response;
    }
    let mut rt = RichText::new(text)
        .size(theme::FONT_XS)
        .strong()
        .color(if active {
            theme::STATUS_GOOD
        } else {
            theme::TEXT_MUTED
        });
    if !active {
        rt = rt.strikethrough();
    }
    ui.add(
        egui::Button::new(rt)
            .fill(theme::BG_ELEVATED)
            .stroke(Stroke::new(
                1.0_f32,
                if active {
                    theme::STATUS_GOOD.gamma_multiply(0.75)
                } else {
                    theme::BORDER
                },
            ))
            .corner_radius(CornerRadius::same(2))
            .min_size(egui::vec2(0.0, 18.0)),
    )
}

/// Merchant-aware listing grouping: keeps distinct InstantBuyout listings separate,
/// while collapsing duplicate non-buyout same-account same-price spam into `(first_idx, count)`.
fn group_display_listings(listings: &[Listing]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (idx, l) in listings.iter().enumerate() {
        let acct = l.account.trim();
        if l.buyout_kind == BuyoutKind::InstantBuyout || acct.is_empty() {
            out.push((idx, 1));
            continue;
        }
        let out_len = out.len();
        if let Some(entry) = out
            .iter_mut()
            .enumerate()
            .find(|(pos, (other_idx, _))| {
                let o = &listings[*other_idx];
                let same_acct = o.buyout_kind != BuyoutKind::InstantBuyout
                    && o.account.trim().eq_ignore_ascii_case(acct);
                let exact_same =
                    o.currency == l.currency && (o.price_amount - l.price_amount).abs() < 1e-6;
                let adjacent_ladder = out_len.saturating_sub(*pos) <= 2;
                same_acct && (exact_same || adjacent_ladder)
            })
            .map(|(_, e)| e)
        {
            entry.1 += 1;
        } else {
            out.push((idx, 1));
        }
    }
    out
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_compare_mods_pairs_exact_and_family_mods() {
        let left = vec![
            mk_compare_mod(
                "Adds 10 to 17 Physical Damage to Attacks".into(),
                theme::TEXT_PRIMARY,
                None,
            ),
            mk_compare_mod("+133 to maximum Life".into(), theme::TEXT_PRIMARY, None),
            mk_compare_mod(
                "Adds 2 to 3 Fire damage to Attacks".into(),
                theme::TEXT_PRIMARY,
                None,
            ),
            mk_compare_mod("+40% to Cold Resistance".into(), theme::TEXT_PRIMARY, None),
            mk_compare_mod("+32% to Fire Resistance".into(), theme::TEXT_PRIMARY, None),
            mk_compare_mod("15% increased Cast Speed".into(), theme::TEXT_PRIMARY, None),
        ];
        let right = vec![
            mk_compare_mod(
                "Adds 7 to 17 Physical Damage to Attacks".into(),
                theme::TEXT_SECONDARY,
                None,
            ),
            mk_compare_mod("+149 to Evasion Rating".into(), theme::TEXT_SECONDARY, None),
            mk_compare_mod("+139 to maximum Life".into(), theme::TEXT_SECONDARY, None),
            mk_compare_mod(
                "16% increased Cast Speed".into(),
                theme::TEXT_SECONDARY,
                None,
            ),
            mk_compare_mod(
                "+38% to Fire Resistance".into(),
                theme::TEXT_SECONDARY,
                None,
            ),
            mk_compare_mod(
                "+31% to Lightning Resistance".into(),
                theme::TEXT_SECONDARY,
                None,
            ),
        ];
        let rows = align_compare_mods(left, right);
        let find_left = |needle: &str| {
            rows.iter()
                .find(|(l, _, _)| l.as_ref().is_some_and(|m| m.text.contains(needle)))
                .unwrap()
        };

        let (l_phys, r_phys, ex_phys) = find_left("Physical Damage");
        assert!(*ex_phys);
        assert!(r_phys.as_ref().unwrap().text.contains("7 to 17"));
        assert!(
            (r_phys.as_ref().unwrap().val.unwrap() - l_phys.as_ref().unwrap().val.unwrap() + 1.5)
                .abs()
                < 1e-6
        );

        assert!(find_left("maximum Life").2);
        assert!(find_left("Cast Speed").2);
        assert!(find_left("Fire Resistance").2);

        let (_, r_cold, ex_cold) = find_left("Cold Resistance");
        assert!(!ex_cold);
        assert!(r_cold
            .as_ref()
            .unwrap()
            .text
            .contains("Lightning Resistance"));

        assert!(find_left("Fire damage to Attacks").1.is_none());
        let ev_row = rows
            .iter()
            .find(|(_, r, _)| {
                r.as_ref()
                    .is_some_and(|m| m.text.contains("Evasion Rating"))
            })
            .unwrap();
        assert!(ev_row.0.is_none());
    }

    #[test]
    fn group_display_listings_collapses_whisper_spam_but_keeps_merchant_buyouts() {
        let mk = |id: &str, acct: &str, price: f64, bk: BuyoutKind| Listing {
            listing_id: id.into(),
            price_amount: price,
            currency: "exalted".into(),
            price_ex: Some(price),
            socketable_value_ex: 0.0,
            adjusted_price_ex: Some(price),
            indexed: None,
            account: acct.into(),
            seller_status: SellerStatus::Online,
            item_summary: poe2_price_core::ItemSummary {
                name: id.into(),
                type_line: "Ring".into(),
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
            buyout_kind: bk,
            similarity_score: 1.0,
            diff_summary: None,
        };
        let list = vec![
            mk("m1", "merchant1", 10.0, BuyoutKind::InstantBuyout),
            mk("m2", "merchant1", 10.0, BuyoutKind::InstantBuyout),
            mk("w1", "spammer", 5.0, BuyoutKind::WhisperBuyout),
            mk("w2", "SPAMMER", 5.0, BuyoutKind::WhisperBuyout),
            mk("w3", "spammer", 5.0, BuyoutKind::DumpTab),
            mk("w4", "other", 5.0, BuyoutKind::WhisperBuyout),
        ];
        assert_eq!(
            group_display_listings(&list),
            vec![(0, 1), (1, 1), (2, 3), (5, 1)]
        );
    }
}
