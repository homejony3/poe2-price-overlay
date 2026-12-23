use crate::config::AppConfig;
use crate::theme;
use crate::tray;
use crate::win;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke};
use global_hotkey::GlobalHotKeyManager;
use poe2_price_core::{
    app_data_dir, format_price, format_price_short, parse_item_text_with_bases, Confidence,
    FilterRow, ParsedItem, PriceEngine, PriceResult, PriceSource, SearchMode, TradeClient,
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

#[derive(Debug)]
pub enum AppEvent {
    PriceCheck {
        raw_text: String,
        game_hwnd: Option<isize>,
    },
    PriceResult {
        seq: u64,
        result: PriceResult,
    },
    SessionQueued {
        id: u64,
        item: ParsedItem,
        raw_text: String,
        instant: PriceResult,
    },
    SessionPriced {
        id: u64,
        result: PriceResult,
    },
    MarketRefreshed {
        stats_count: usize,
        divine_in_ex: Option<f64>,
        ninja_count: usize,
        leagues: Vec<String>,
        error: Option<String>,
    },
    TrendsSynced {
        added: usize,
        total: usize,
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
    pub raw_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionItemStatus {
    Pending,
    Pricing,
    Done,
    Error(String),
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

    active_tab: Tab,
    last_game_hwnd: Option<isize>,
    was_focused: bool,
    toast: Option<(String, Instant)>,

    // Item tab state
    loading: bool,
    current_seq: u64,
    current_item: Option<ParsedItem>,
    current_result: Option<PriceResult>,
    current_mode: SearchMode,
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
    ninja_last_update: String,
    market_refreshing: bool,
    trends_syncing: bool,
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
        tx: Sender<AppEvent>,
        rx: Receiver<AppEvent>,
        startup_warning: Option<String>,
    ) -> Self {
        theme::apply_poe2_theme(&ctx);

        let engine = engine_slot.read().unwrap_or_else(|e| e.into_inner()).clone();
        let stats_count = engine
            .stats
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .total_stats;
        let obs_count = engine.observation_count();
        let (ninja_count, divine_in_ex, ninja_last_update) = {
            let n = engine.ninja.read().unwrap_or_else(|e| e.into_inner());
            let upd = n
                .last_fetched_utc
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "Not loaded yet".to_string());
            (n.by_name.len(), n.divine_in_ex, upd)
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
            active_tab: Tab::Item,
            last_game_hwnd: None,
            was_focused: false,
            toast: startup_warning.map(|w| (w, Instant::now() + Duration::from_secs(6))),
            loading: false,
            current_seq: 0,
            current_item: None,
            current_result: None,
            current_mode: SearchMode::Standard,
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
            ninja_last_update,
            market_refreshing: false,
            trends_syncing: false,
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
            let leagues = trade.fetch_leagues().await.unwrap_or_default();
            match engine.refresh_market(force).await {
                Ok((stats_count, divine_in_ex)) => {
                    let ninja_count = engine
                        .ninja
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .by_name
                        .len();
                    let _ = tx.send(AppEvent::MarketRefreshed {
                        stats_count,
                        divine_in_ex,
                        ninja_count,
                        leagues,
                        error: None,
                    });
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::MarketRefreshed {
                        stats_count: engine
                            .stats
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .total_stats,
                        divine_in_ex: engine
                            .ninja
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .divine_in_ex,
                        ninja_count: engine
                            .ninja
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .by_name
                            .len(),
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
        self.current_seq += 1;
        let seq = self.current_seq;
        self.current_mode = mode;
        self.current_item = Some(item.clone());
        self.paste_error = None;

        let engine = self.current_engine();

        // Instant local estimate on frame 1.
        let instant = engine.predict_instant(&item, mode);
        if overrides.is_none() {
            self.editable_filters = instant.filters.clone();
        }
        self.divine_in_ex = instant.divine_in_ex.or(self.divine_in_ex);
        if also_add_to_session {
            self.enqueue_session_item(item.clone(), item.raw_text.clone(), false);
            self.apply_result_to_session(&item.raw_text, &instant);
        }
        let is_ninja = instant.source == PriceSource::Ninja;
        self.current_result = Some(instant);

        if is_ninja && overrides.is_none() {
            self.loading = false;
            return;
        }

        if force_live || self.config.auto_live_search {
            self.loading = true;
            let tx = self.tx.clone();
            let ctx_clone = ctx.clone();
            self.rt.spawn(async move {
                let result = engine.check(item, mode, overrides).await;
                let _ = tx.send(AppEvent::PriceResult { seq, result });
                ctx_clone.request_repaint();
            });
        } else {
            self.loading = false;
        }
    }

    fn enqueue_session_item(&mut self, item: ParsedItem, raw_text: String, auto_queue: bool) {
        if self.session_items.iter().any(|e| e.raw_text == raw_text) {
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
            raw_text,
        });
        if auto_queue && self.config.auto_price_session {
            let _ = self.session_queue_tx.send(SessionJob { id, item });
        }
    }

    fn apply_result_to_session(&mut self, raw_text: &str, result: &PriceResult) {
        if let Some(entry) = self.session_items.iter_mut().find(|e| e.raw_text == raw_text) {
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
                    self.obs_count = self.current_engine().observation_count();
                    if seq == self.current_seq {
                        self.loading = false;
                        self.editable_filters = result.filters.clone();
                        self.divine_in_ex = result.divine_in_ex.or(self.divine_in_ex);
                        self.apply_result_to_session(&result.item.raw_text, &result);
                        self.current_result = Some(result);
                    } else {
                        self.apply_result_to_session(&result.item.raw_text, &result);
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
                            item,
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
                            recommendation: instant.recommendation,
                            source: Some(instant.source),
                            raw_text,
                        });
                    }
                }
                AppEvent::SessionPriced { id, result } => {
                    self.obs_count = self.current_engine().observation_count();
                    self.divine_in_ex = result.divine_in_ex.or(self.divine_in_ex);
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
                        entry.recommendation = result.recommendation;
                        entry.source = Some(result.source);
                    }
                }
                AppEvent::MarketRefreshed {
                    stats_count,
                    divine_in_ex,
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
                    self.ninja_last_update = chrono::Utc::now()
                        .format("%Y-%m-%d %H:%M UTC")
                        .to_string();
                    if !leagues.is_empty() {
                        self.available_leagues = leagues;
                    }
                    self.settings_msg = match error {
                        Some(e) => Some(format!("Refresh warning: {}", e)),
                        None => Some(format!(
                            "Updated {} stats · {} poe.ninja items",
                            stats_count, ninja_count
                        )),
                    };
                    // Release temporary JSON parse buffers back to Windows.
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
        win::hide_overlay(hwnd_val, target);
        self.was_focused = false;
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

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        let hwnd = win::ensure_hwnd(&self.hwnd);
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_HEADER)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
                    .inner_margin(Margin::symmetric(10, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 4.5, theme::GOLD);

                    let drag_resp = ui.add(
                        egui::Label::new(
                            RichText::new("PoE2 Price")
                                .size(13.5)
                                .strong()
                                .color(theme::GOLD),
                        )
                        .sense(egui::Sense::drag()),
                    );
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
                        if ui
                            .add(
                                egui::Button::new(RichText::new("✕").size(12.0).color(theme::TEXT_MUTED))
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE),
                            )
                            .on_hover_text("Hide to tray (Esc)")
                            .clicked()
                        {
                            self.hide_window(true);
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("—").size(12.0).color(theme::TEXT_MUTED))
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE),
                            )
                            .on_hover_text("Minimize to tray")
                            .clicked()
                        {
                            self.hide_window(true);
                        }
                    });
                });
            });
    }

    fn render_item_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if let Some(wait) = self.current_engine().current_rate_limit_wait() {
                    theme::tinted_frame(theme::AMBER_BG, theme::AMBER).show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Rate limited — retrying in {}s", wait.as_secs().max(1)))
                                .color(theme::AMBER)
                                .strong(),
                        );
                    });
                    ui.add_space(6.0);
                }

                if let Some(item) = self.current_item.clone() {
                    let (fg, tint_bg) = theme::rarity_accent(item.rarity);
                    theme::tinted_frame(tint_bg, fg.gamma_multiply(0.45)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(item.display_name())
                                .size(17.5)
                                .strong()
                                .color(fg),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            ui.label(
                                RichText::new(&item.item_class)
                                    .size(theme::FONT_SM)
                                    .color(theme::TEXT_MUTED),
                            );
                            if let Some(ilvl) = item.ilvl {
                                theme::pill_badge(
                                    ui,
                                    &format!("iLvl {}", ilvl),
                                    theme::TEXT_PRIMARY,
                                    theme::BG_CARD,
                                );
                            }
                            if let Some(q) = item.quality {
                                theme::pill_badge(
                                    ui,
                                    &format!("Q+{}%", q),
                                    theme::SKY,
                                    theme::SKY_BG,
                                );
                            }
                            if item.corrupted {
                                theme::pill_badge(ui, "CORRUPTED", theme::CRIMSON, theme::CRIMSON_BG);
                            }
                            if item.unidentified {
                                theme::pill_badge(ui, "UNID", theme::AMBER, theme::AMBER_BG);
                            }
                        });
                    });

                    ui.add_space(8.0);

                    if let Some(res) = self.current_result.clone() {
                        let est = &res.estimate;
                        theme::card_frame().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if let Some(err) = &res.error {
                                ui.colored_label(theme::CRIMSON, format!("Error: {}", err));
                                ui.add_space(4.0);
                            }

                            // Hero price line + badges.
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format_price(est.list_price_ex, res.divine_in_ex))
                                        .size(25.0)
                                        .strong()
                                        .color(theme::GOLD),
                                );
                                let (c_fg, c_bg) = theme::confidence_colors(est.confidence);
                                theme::pill_badge(ui, &est.confidence.label().to_uppercase(), c_fg, c_bg);
                                theme::pill_badge(ui, res.source.label(), theme::SKY, theme::SKY_BG);
                                if self.loading {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("Refining...")
                                            .size(theme::FONT_SM)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                            });

                            ui.add_space(6.0);

                            // 3-tile KPI strip.
                            ui.columns(3, |cols| {
                                kpi_mini_tile(
                                    &mut cols[0],
                                    "QUICK SELL",
                                    &format_price_short(est.quick_sell_ex, res.divine_in_ex),
                                    theme::TEXT_PRIMARY,
                                    theme::BG_INPUT,
                                    theme::BORDER_SUBTLE,
                                );
                                kpi_mini_tile(
                                    &mut cols[1],
                                    "LIST PRICE",
                                    &format_price_short(est.list_price_ex, res.divine_in_ex),
                                    theme::GOLD,
                                    theme::GOLD_BG,
                                    theme::GOLD.gamma_multiply(0.5),
                                );
                                kpi_mini_tile(
                                    &mut cols[2],
                                    "HIGH END",
                                    &format_price_short(est.high_ex, res.divine_in_ex),
                                    theme::EMERALD,
                                    theme::BG_INPUT,
                                    theme::BORDER_SUBTLE,
                                );
                            });

                            if est.high_ex > est.quick_sell_ex {
                                ui.add_space(6.0);
                                theme::draw_price_range_bar(
                                    ui,
                                    est.quick_sell_ex,
                                    est.list_price_ex,
                                    est.high_ex,
                                );
                            }

                            ui.add_space(6.0);

                            // Recommendation callout banner.
                            let (rec_fg, rec_bg) = if res.recommendation.contains("Vendor") {
                                (theme::CRIMSON, theme::CRIMSON_BG)
                            } else if res.recommendation.contains("uncertain") {
                                (theme::AMBER, theme::AMBER_BG)
                            } else {
                                (theme::EMERALD, theme::EMERALD_BG)
                            };
                            theme::tinted_frame(rec_bg, rec_fg.gamma_multiply(0.5)).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(&res.recommendation).strong().color(rec_fg));
                            });

                            if est.n_raw > 0 || res.knn_estimate.is_some() || !est.notes.is_empty() {
                                ui.add_space(4.0);
                                if est.n_raw > 0 {
                                    ui.label(
                                        RichText::new(format!(
                                            "Sample: {}/{} valid listings after anti-bait & dedupe",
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
                                        .color(theme::SKY),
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

                        // Mode switcher + action buttons.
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

                            if ui
                                .add(theme::action_btn(
                                    "Live",
                                    theme::EMERALD,
                                    theme::EMERALD_BG,
                                    theme::EMERALD.gamma_multiply(0.6),
                                ))
                                .clicked()
                            {
                                self.start_price_check(
                                    item.clone(),
                                    self.current_mode,
                                    None,
                                    ctx,
                                    false,
                                    true,
                                );
                            }
                            if ui
                                .add(theme::action_btn(
                                    "Apply Filters",
                                    theme::GOLD,
                                    theme::GOLD_BG,
                                    theme::GOLD.gamma_multiply(0.6),
                                ))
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
                            if let Some(url) = &res.trade_url {
                                if ui
                                    .add(theme::action_btn(
                                        "Trade ↗",
                                        theme::SKY,
                                        theme::SKY_BG,
                                        theme::SKY.gamma_multiply(0.55),
                                    ))
                                    .clicked()
                                {
                                    win::open_url_browser(url);
                                }
                            }
                            if ui
                                .add(theme::action_btn(
                                    "+ Session",
                                    theme::TEXT_PRIMARY,
                                    theme::BG_CARD_ALT,
                                    theme::BORDER_SUBTLE,
                                ))
                                .clicked()
                            {
                                let raw = item.raw_text.clone();
                                self.enqueue_session_item(item.clone(), raw.clone(), false);
                                self.apply_result_to_session(&raw, &res);
                                self.set_toast("Saved to session", 2);
                            }
                        });

                        ui.add_space(8.0);

                        // Filters card.
                        if !self.editable_filters.is_empty() {
                            theme::card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new("Filters").strong().color(theme::TEXT_PRIMARY));
                                ui.add_space(3.0);
                                egui::Grid::new("filters_grid")
                                    .striped(true)
                                    .num_columns(5)
                                    .spacing([6.0, 4.0])
                                    .show(ui, |ui| {
                                        ui.label("");
                                        ui.label(RichText::new("Mod").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.label(RichText::new("Val").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.label(RichText::new("Min").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.label(RichText::new("Max").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.end_row();

                                        for row in &mut self.editable_filters {
                                            ui.checkbox(&mut row.enabled, "");
                                            let label_short = truncate_str(&row.label, 34);
                                            ui.horizontal(|ui| {
                                                let kind_col = match row.kind.as_str() {
                                                    "pseudo" => theme::GOLD,
                                                    "implicit" => theme::SKY,
                                                    _ => theme::TEXT_MUTED,
                                                };
                                                theme::pill_badge(ui, &row.kind[..row.kind.len().min(3)], kind_col, theme::BG_INPUT);
                                                ui.label(label_short).on_hover_text(format!(
                                                    "{} [{}]",
                                                    row.label, row.kind
                                                ));
                                            });
                                            ui.label(format!("{:.0}", row.value));

                                            let mut min_v = row.min.unwrap_or(0.0);
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut min_v)
                                                        .speed(1.0)
                                                        .max_decimals(1),
                                                )
                                                .changed()
                                            {
                                                row.min = (min_v != 0.0).then_some(min_v);
                                            }

                                            let mut max_v = row.max.unwrap_or(0.0);
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut max_v)
                                                        .speed(1.0)
                                                        .max_decimals(1),
                                                )
                                                .changed()
                                            {
                                                row.max = (max_v != 0.0).then_some(max_v);
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                            ui.add_space(8.0);
                        }

                        // Listings card.
                        if !res.listings.is_empty() {
                            theme::card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Listings").strong());
                                    theme::pill_badge(
                                        ui,
                                        &format!("{} total", res.search_total),
                                        theme::TEXT_MUTED,
                                        theme::BG_INPUT,
                                    );
                                });
                                ui.add_space(3.0);
                                egui::Grid::new("listings_grid")
                                    .striped(true)
                                    .num_columns(4)
                                    .spacing([12.0, 4.0])
                                    .show(ui, |ui| {
                                        ui.label(RichText::new("Listed").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.label(RichText::new("Ex Eq.").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.label(RichText::new("Age").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.label(RichText::new("Account").size(theme::FONT_SM).color(theme::TEXT_MUTED));
                                        ui.end_row();

                                        for l in &res.listings {
                                            ui.label(format!("{} {}", l.price_amount, l.currency));
                                            ui.label(
                                                RichText::new(
                                                    l.price_ex
                                                        .map(|ex| format_price_short(ex, res.divine_in_ex))
                                                        .unwrap_or_else(|| "—".to_string()),
                                                )
                                                .color(theme::GOLD),
                                            );
                                            ui.label(
                                                RichText::new(format_age(l.indexed))
                                                    .color(theme::TEXT_MUTED),
                                            );
                                            ui.label(truncate_str(&l.account, 18));
                                            ui.end_row();
                                        }
                                    });
                            });
                        }
                    }
                } else {
                    theme::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("Ready to price-check")
                                .size(16.0)
                                .strong()
                                .color(theme::GOLD),
                        );
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(format!(
                                "Hover any item in Path of Exile 2 and press {} for an instant price estimate.",
                                self.config.hotkey
                            ))
                            .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Toggle tray window: {}  •  Capture mode: {}  •  Hide: Esc",
                                self.config.toggle_overlay_hotkey,
                                self.config.capture_toggle_hotkey
                            ))
                            .size(theme::FONT_SM)
                            .color(theme::TEXT_MUTED),
                        );
                    });
                }

                ui.add_space(8.0);
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::CollapsingHeader::new(RichText::new("Paste item text").strong())
                        .default_open(self.current_item.is_none())
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.paste_buffer)
                                    .desired_rows(5)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("Item Class: ...\nRarity: ..."),
                            );
                            if let Some(err) = &self.paste_error {
                                ui.colored_label(theme::CRIMSON, err);
                            }
                            ui.add_space(4.0);
                            if ui
                                .add(theme::action_btn(
                                    "Check pasted item",
                                    theme::GOLD,
                                    theme::GOLD_BG,
                                    theme::GOLD.gamma_multiply(0.7),
                                ))
                                .clicked()
                            {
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
        let total_quick: f64 = self.session_items.iter().filter_map(|e| e.quick_sell_ex).sum();
        let total_list: f64 = self.session_items.iter().filter_map(|e| e.list_price_ex).sum();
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
                if ui
                    .add(theme::action_btn(
                        if cap_on { "● Capture ON" } else { "○ Capture OFF" },
                        if cap_on { theme::EMERALD } else { theme::TEXT_MUTED },
                        if cap_on { theme::EMERALD_BG } else { theme::BG_INPUT },
                        if cap_on { theme::EMERALD } else { theme::BORDER_SUBTLE },
                    ))
                    .clicked()
                {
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
            ui.columns(2, |cols| {
                kpi_mini_tile(
                    &mut cols[0],
                    "TOTAL LIST VALUE",
                    &format_price(total_list, self.divine_in_ex),
                    theme::GOLD,
                    theme::GOLD_BG,
                    theme::GOLD.gamma_multiply(0.5),
                );
                kpi_mini_tile(
                    &mut cols[1],
                    "QUICK SELL TOTAL",
                    &format_price_short(total_quick, self.divine_in_ex),
                    theme::EMERALD,
                    theme::EMERALD_BG,
                    theme::EMERALD.gamma_multiply(0.45),
                );
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                theme::pill_badge(ui, &format!("Narrow {}", n_narrow), theme::EMERALD, theme::EMERALD_BG);
                theme::pill_badge(ui, &format!("List {}", n_list), theme::GOLD, theme::GOLD_BG);
                theme::pill_badge(ui, &format!("Vendor {}", n_vendor), theme::CRIMSON, theme::CRIMSON_BG);
                theme::pill_badge(ui, &format!("? {}", n_uncertain), theme::AMBER, theme::AMBER_BG);
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .add(theme::action_btn(
                        "Export CSV",
                        theme::SKY,
                        theme::SKY_BG,
                        theme::SKY.gamma_multiply(0.55),
                    ))
                    .clicked()
                {
                    self.export_session_csv();
                }
                if ui
                    .add(theme::action_btn(
                        "Clear",
                        theme::CRIMSON,
                        theme::CRIMSON_BG,
                        theme::CRIMSON.gamma_multiply(0.5),
                    ))
                    .clicked()
                {
                    self.session_items.clear();
                    self.last_export_msg = None;
                }
            });
            if let Some(msg) = &self.last_export_msg {
                ui.label(RichText::new(msg).size(theme::FONT_SM).color(theme::EMERALD));
            }
        });

        ui.add_space(8.0);

        let mut order: Vec<usize> = (0..self.session_items.len()).collect();
        order.sort_by(|&a, &b| {
            let pa = self.session_items[a].list_price_ex.unwrap_or(-1.0);
            let pb = self.session_items[b].list_price_ex.unwrap_or(-1.0);
            pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut run_narrow_for: Option<ParsedItem> = None;
        let mut remove_idx: Option<usize> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if order.is_empty() {
                    theme::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("No items in session yet. Turn Capture Mode ON or press Alt+L on an item.")
                                .color(theme::TEXT_MUTED),
                        );
                    });
                    return;
                }
                for idx in order {
                    let e = &self.session_items[idx];
                    let (fg, _bg) = theme::rarity_accent(e.item.rarity);
                    theme::card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(e.item.display_name()).strong().color(fg));
                                let price_str = e
                                    .list_price_ex
                                    .map(|v| format_price_short(v, self.divine_in_ex))
                                    .unwrap_or_else(|| "—".to_string());
                                ui.horizontal_wrapped(|ui| {
                                    theme::pill_badge(ui, &price_str, theme::GOLD, theme::GOLD_BG);
                                    let (cf, cb) = theme::confidence_colors(e.confidence);
                                    match &e.status {
                                        SessionItemStatus::Pending => {
                                            theme::pill_badge(ui, "Pending", theme::TEXT_MUTED, theme::BG_INPUT);
                                        }
                                        SessionItemStatus::Pricing => {
                                            theme::pill_badge(ui, "Refining...", theme::SKY, theme::SKY_BG);
                                        }
                                        SessionItemStatus::Error(err) => {
                                            theme::pill_badge(ui, &truncate_str(err, 22), theme::CRIMSON, theme::CRIMSON_BG);
                                        }
                                        SessionItemStatus::Done => {
                                            theme::pill_badge(ui, e.confidence.label(), cf, cb);
                                            ui.label(
                                                RichText::new(&e.recommendation)
                                                    .size(theme::FONT_SM)
                                                    .color(theme::TEXT_MUTED),
                                            );
                                        }
                                    }
                                });
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("✕").clicked() {
                                    remove_idx = Some(idx);
                                }
                                if ui
                                    .add(theme::action_btn(
                                        "Narrow",
                                        theme::GOLD,
                                        theme::GOLD_BG,
                                        theme::GOLD.gamma_multiply(0.55),
                                    ))
                                    .clicked()
                                {
                                    run_narrow_for = Some(e.item.clone());
                                }
                            });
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
                                for opt in ["online", "securable", "any"] {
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
                        if ui
                            .add(theme::action_btn(
                                "Refresh Prices",
                                theme::SKY,
                                theme::SKY_BG,
                                theme::SKY.gamma_multiply(0.55),
                            ))
                            .clicked()
                        {
                            self.trigger_market_refresh(true, ctx.clone());
                        }
                        if ui
                            .add_enabled(
                                !self.trends_syncing,
                                theme::action_btn(
                                    "Sync Market Trends",
                                    theme::EMERALD,
                                    theme::EMERALD_BG,
                                    theme::EMERALD.gamma_multiply(0.55),
                                ),
                            )
                            .clicked()
                        {
                            self.trigger_sync_trends(ctx.clone());
                        }
                        if self.market_refreshing || self.trends_syncing {
                            ui.spinner();
                        }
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
                    ui.label(RichText::new("Search & Automation").strong().color(theme::GOLD));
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
                        &mut self.config.restore_clipboard,
                        "Restore clipboard after Alt+L",
                    );
                    ui.checkbox(
                        &mut self.config.hide_on_focus_loss,
                        "Hide overlay to tray on focus loss",
                    );
                    ui.checkbox(
                        &mut self.config.auto_price_session,
                        "Auto-price session items",
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(theme::action_btn(
                                "Save Settings",
                                theme::GOLD,
                                theme::GOLD_BG,
                                theme::GOLD.gamma_multiply(0.75),
                            ))
                            .clicked()
                        {
                            match self.config.save() {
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
                                    .color(theme::EMERALD),
                            );
                        }
                    });
                });

                ui.add_space(8.0);

                // Card 4: System Status
                theme::card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Status").strong().color(theme::GOLD));
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new("Renderer: Software GDI (G-Sync safe, 0 GPU flicker)")
                            .size(theme::FONT_SM)
                            .color(theme::EMERALD),
                    );
                    ui.label(
                        RichText::new(format!(
                            "Stats index: {} (O(1) zero-regex)  •  Trend DB: {} listings",
                            self.stats_count, self.obs_count
                        ))
                        .size(theme::FONT_SM)
                        .color(theme::TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(format!(
                            "poe.ninja: {} items  •  Divine: {}  •  {}",
                            self.ninja_count,
                            self.divine_in_ex
                                .map(|d| format!("{:.1} ex", d))
                                .unwrap_or_else(|| "—".to_string()),
                            self.ninja_last_update
                        ))
                        .size(theme::FONT_SM)
                        .color(theme::TEXT_MUTED),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Tip: Set PoE2 to Windowed Fullscreen.")
                                .size(theme::FONT_SM)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(theme::action_btn(
                                    "Quit",
                                    theme::CRIMSON,
                                    theme::CRIMSON_BG,
                                    theme::CRIMSON.gamma_multiply(0.6),
                                ))
                                .clicked()
                            {
                                tray::remove_tray_icon();
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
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
        self.drain_events(ctx);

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
        if self.config.hide_on_focus_loss && self.was_focused && !is_focused {
            self.hide_window(false);
            return;
        }
        self.was_focused = is_focused;

        self.render_top_bar(ctx);

        let central_frame = egui::Frame::new()
            .fill(theme::BG_DARK)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_OUTER))
            .inner_margin(Margin::same(10));

        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ctx, |ui| {
                if let Some((msg, until)) = &self.toast {
                    if Instant::now() < *until {
                        theme::tinted_frame(theme::SKY_BG, theme::SKY.gamma_multiply(0.6)).show(
                            ui,
                            |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(msg).size(theme::FONT_SM).color(theme::TEXT_PRIMARY));
                            },
                        );
                        ui.add_space(6.0);
                    } else {
                        self.toast = None;
                    }
                }

                match self.active_tab {
                    Tab::Item => self.render_item_tab(ui, ctx),
                    Tab::Session => self.render_session_tab(ui, ctx),
                    Tab::Settings => self.render_settings_tab(ui, ctx),
                }
            });
    }

    fn on_exit(&mut self, _ctx: &egui::Context) {
        tray::remove_tray_icon();
    }
}

fn kpi_mini_tile(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    fg: Color32,
    bg: Color32,
    border: Color32,
) {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(label)
                    .size(9.5)
                    .color(theme::TEXT_MUTED)
                    .strong(),
            );
            ui.label(RichText::new(value).size(14.5).strong().color(fg));
        });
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

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}
