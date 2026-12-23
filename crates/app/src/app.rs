use crate::config::AppConfig;
use crate::win;
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
use global_hotkey::GlobalHotKeyManager;
use poe2_price_core::{
    app_data_dir, format_price, format_price_short, parse_item_text_with_bases, Confidence,
    FilterRow, KnnPredictor, NinjaPrices, ParsedItem, PriceEngine, PriceResult, PriceSource,
    Rarity, SearchMode, StatDb, TradeClient,
};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Item,
    Session,
    Settings,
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
    SessionAdd(String),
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
    Toast(String),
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
    pub engine: Arc<PriceEngine>,
    pub trade: Arc<TradeClient>,
    pub tx: Sender<AppEvent>,
    pub rx: Receiver<AppEvent>,
    pub session_queue_tx: tokio::sync::mpsc::UnboundedSender<(u64, ParsedItem)>,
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
    divine_in_ex: Option<f64>,
    ninja_last_update: String,
    market_refreshing: bool,
    settings_msg: Option<String>,
}

impl OverlayApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        rt: tokio::runtime::Handle,
        hotkey_manager: Option<GlobalHotKeyManager>,
        hwnd: Arc<AtomicIsize>,
        capture_enabled: Arc<AtomicBool>,
        restore_clipboard: Arc<AtomicBool>,
        tx: Sender<AppEvent>,
        rx: Receiver<AppEvent>,
        startup_warning: Option<String>,
    ) -> Self {
        apply_dark_theme(&cc.egui_ctx);

        // Grab native HWND via raw-window-handle if available.
        if let Ok(wh) = raw_window_handle::HasWindowHandle::window_handle(cc) {
            if let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw() {
                hwnd.store(h.hwnd.get(), Ordering::Relaxed);
            }
        }

        let data_dir = app_data_dir();
        let cache_dir = data_dir.join("cache");
        let obs_path = data_dir.join("data").join("observations.jsonl");

        let trade = Arc::new(TradeClient::new().expect("Failed to initialize HTTP client"));

        // Try loading cached stats/ninja synchronously so startup is instant.
        let initial_stats = std::fs::read_to_string(cache_dir.join("stats.json"))
            .ok()
            .and_then(|raw| {
                let mut db = StatDb::from_json_str(&raw).ok()?;
                if let Ok(items_raw) = std::fs::read_to_string(cache_dir.join("items.json")) {
                    db.load_base_types_from_items_json(&items_raw);
                }
                Some(db)
            })
            .unwrap_or_else(|| {
                StatDb::from_json_str(r#"{"result":[]}"#).expect("empty stats db valid")
            });

        let initial_ninja = NinjaPrices::load_cache(&cache_dir, &config.league)
            .unwrap_or_else(|| NinjaPrices::empty(&config.league));
        let knn = KnnPredictor::load(obs_path);

        let stats_count = initial_stats.total_stats;
        let ninja_count = initial_ninja.by_name.len();
        let divine_in_ex = initial_ninja.divine_in_ex;
        let ninja_last_update = initial_ninja
            .last_fetched_utc
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|| "Not loaded yet".to_string());

        let engine = Arc::new(PriceEngine::new(
            trade.clone(),
            initial_stats,
            initial_ninja,
            knn,
            config.league.clone(),
            config.search_config(),
            config.thresholds(),
            config.max_listings,
            cache_dir,
        ));

        // Single sequential session-pricing worker.
        let (sq_tx, mut sq_rx) = tokio::sync::mpsc::unbounded_channel::<(u64, ParsedItem)>();
        let worker_engine = engine.clone();
        let worker_tx = tx.clone();
        let worker_ctx = cc.egui_ctx.clone();
        rt.spawn(async move {
            while let Some((id, item)) = sq_rx.recv().await {
                let result = worker_engine.check(item, SearchMode::Standard, None).await;
                let _ = worker_tx.send(AppEvent::SessionPriced { id, result });
                worker_ctx.request_repaint();
            }
        });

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
            engine,
            trade,
            tx,
            rx,
            session_queue_tx: sq_tx,
            hwnd,
            capture_enabled,
            restore_clipboard,
            active_tab: Tab::Settings, // Visible on launch so user knows overlay is running.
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
            divine_in_ex,
            ninja_last_update,
            market_refreshing: false,
            settings_msg: None,
        };

        // Kick off background refresh of stats, ninja prices, and leagues immediately.
        app.trigger_market_refresh(false, cc.egui_ctx.clone());
        app
    }

    fn set_toast(&mut self, msg: impl Into<String>, secs: u64) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(secs)));
    }

    fn trigger_market_refresh(&mut self, force: bool, ctx: egui::Context) {
        if self.market_refreshing {
            return;
        }
        self.market_refreshing = true;
        let engine = self.engine.clone();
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

    fn start_price_check(
        &mut self,
        item: ParsedItem,
        mode: SearchMode,
        overrides: Option<Vec<FilterRow>>,
        ctx: &egui::Context,
        also_add_to_session: bool,
    ) {
        self.active_tab = Tab::Item;
        self.current_seq += 1;
        let seq = self.current_seq;
        self.loading = true;
        self.current_mode = mode;
        self.current_item = Some(item.clone());
        if overrides.is_none() {
            self.editable_filters.clear();
        }
        self.paste_error = None;

        if also_add_to_session {
            self.enqueue_session_item(item.clone(), item.raw_text.clone(), false);
        }

        let engine = self.engine.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();
        self.rt.spawn(async move {
            let result = engine.check(item, mode, overrides).await;
            let _ = tx.send(AppEvent::PriceResult { seq, result });
            ctx_clone.request_repaint();
        });
    }

    fn enqueue_session_item(&mut self, item: ParsedItem, raw_text: String, auto_queue: bool) {
        // Deduplicate exact same raw clipboard text already in session.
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
            let _ = self.session_queue_tx.send((id, item));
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
                    let bases = self.engine.base_types();
                    match parse_item_text_with_bases(&raw_text, &bases) {
                        Ok(item) => {
                            self.start_price_check(item, SearchMode::Standard, None, ctx, true);
                        }
                        Err(err) => {
                            self.set_toast(format!("Parse error: {}", err), 4);
                        }
                    }
                }
                AppEvent::PriceResult { seq, result } => {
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
                AppEvent::SessionAdd(raw_text) => {
                    let bases = self.engine.base_types();
                    if let Ok(item) = parse_item_text_with_bases(&raw_text, &bases) {
                        let name = item.display_name();
                        self.enqueue_session_item(item, raw_text, true);
                        self.set_toast(format!("Added to session: {}", name), 2);
                    }
                }
                AppEvent::SessionPriced { id, result } => {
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
                            "Refreshed {} stats & {} poe.ninja items.",
                            stats_count, ninja_count
                        )),
                    };
                }
                AppEvent::Toast(msg) => {
                    self.set_toast(msg, 3);
                }
            }
        }
    }

    fn hide_window(&mut self, restore_game_focus: bool) {
        let hwnd_val = self.hwnd.load(Ordering::Relaxed);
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
                self.last_export_msg = Some(format!("Exported to {}", path.display()));
            }
            Err(err) => {
                self.last_export_msg = Some(format!("Export failed: {}", err));
            }
        }
    }

    fn rebuild_engine_with_config(&mut self) {
        let stats = self
            .engine
            .stats
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let ninja = self
            .engine
            .ninja
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let knn = self
            .engine
            .knn
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let cache_dir = app_data_dir().join("cache");
        self.restore_clipboard
            .store(self.config.restore_clipboard, Ordering::Relaxed);
        self.engine = Arc::new(PriceEngine::new(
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
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(20, 22, 29))
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let drag_resp = ui.add(
                        egui::Label::new(
                            RichText::new("PoE2 Price Overlay")
                                .strong()
                                .color(Color32::from_rgb(225, 198, 130)),
                        )
                        .sense(egui::Sense::drag()),
                    );
                    if drag_resp.drag_started() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }

                    ui.separator();

                    let tab_btn = |ui: &mut egui::Ui, label: String, selected: bool| -> bool {
                        let resp = ui.selectable_label(selected, RichText::new(label).strong());
                        resp.clicked()
                    };

                    if tab_btn(ui, "Item".to_string(), self.active_tab == Tab::Item) {
                        self.active_tab = Tab::Item;
                    }
                    let sess_label = format!("Session ({})", self.session_items.len());
                    if tab_btn(ui, sess_label, self.active_tab == Tab::Session) {
                        self.active_tab = Tab::Session;
                    }
                    if tab_btn(ui, "Settings".to_string(), self.active_tab == Tab::Settings) {
                        self.active_tab = Tab::Settings;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("✕").on_hover_text("Hide (Esc)").clicked() {
                            self.hide_window(true);
                        }
                    });
                });
            });
    }

    fn render_item_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Rate-limit wait banner.
            if let Some(wait) = self.engine.current_rate_limit_wait() {
                ui.colored_label(
                    Color32::from_rgb(255, 180, 70),
                    format!("Rate limited – {}s", wait.as_secs().max(1)),
                );
            }

            if let Some(item) = self.current_item.clone() {
                let rcol = rarity_color(item.rarity);
                ui.label(RichText::new(item.display_name()).size(19.0).strong().color(rcol));
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&item.item_class)
                            .color(Color32::from_rgb(165, 175, 195)),
                    );
                    if let Some(ilvl) = item.ilvl {
                        ui.label(format!("• iLvl {}", ilvl));
                    }
                    if let Some(q) = item.quality {
                        ui.label(format!("• Q+{}%", q));
                    }
                    if item.corrupted {
                        ui.colored_label(Color32::from_rgb(235, 80, 80), "• CORRUPTED");
                    }
                    if item.unidentified {
                        ui.colored_label(Color32::from_rgb(235, 160, 70), "• UNID");
                    }
                });

                ui.add_space(6.0);

                if self.loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Checking {} market...", self.current_mode.label()));
                    });
                    ui.add_space(6.0);
                }

                if let Some(res) = self.current_result.clone() {
                    let est = &res.estimate;
                    egui::Frame::new()
                        .fill(Color32::from_rgb(28, 31, 41))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(58, 64, 82)))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            if let Some(err) = &res.error {
                                ui.colored_label(Color32::from_rgb(240, 100, 100), format!("Error: {}", err));
                            }
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format_price(est.list_price_ex, res.divine_in_ex))
                                        .size(26.0)
                                        .strong()
                                        .color(Color32::from_rgb(245, 210, 120)),
                                );
                                ui.add_space(8.0);
                                let conf_col = confidence_color(est.confidence);
                                ui.colored_label(
                                    conf_col,
                                    format!("[{}]", est.confidence.label()),
                                );
                            });
                            ui.label(format!(
                                "Quick: {}  →  High: {}   •   {}/{} listings   •   {}",
                                format_price_short(est.quick_sell_ex, res.divine_in_ex),
                                format_price_short(est.high_ex, res.divine_in_ex),
                                est.n_used,
                                est.n_raw,
                                res.source.label()
                            ));
                            if let Some((knn_ex, n)) = res.knn_estimate {
                                ui.label(
                                    RichText::new(format!(
                                        "Model estimate: {} ({} similar cached items)",
                                        format_price(knn_ex, res.divine_in_ex),
                                        n
                                    ))
                                    .color(Color32::from_rgb(150, 195, 240)),
                                );
                            }
                            ui.label(
                                RichText::new(&res.recommendation)
                                    .strong()
                                    .color(Color32::from_rgb(140, 230, 160)),
                            );
                            for note in &est.notes {
                                ui.label(
                                    RichText::new(format!("• {}", note))
                                        .small()
                                        .color(Color32::from_rgb(160, 165, 180)),
                                );
                            }
                        });

                    ui.add_space(6.0);

                    // Action buttons.
                    ui.horizontal_wrapped(|ui| {
                        let current_mode = self.current_mode;
                        let mode_btn = |ui: &mut egui::Ui, m: SearchMode| {
                            let selected = current_mode == m;
                            ui.selectable_label(selected, RichText::new(m.label()).strong())
                                .clicked()
                        };
                        if mode_btn(ui, SearchMode::Broad) {
                            self.start_price_check(item.clone(), SearchMode::Broad, None, ctx, false);
                        }
                        if mode_btn(ui, SearchMode::Standard) {
                            self.start_price_check(item.clone(), SearchMode::Standard, None, ctx, false);
                        }
                        if mode_btn(ui, SearchMode::Narrow) {
                            self.start_price_check(item.clone(), SearchMode::Narrow, None, ctx, false);
                        }
                        if ui.button("Search with my filters").clicked() {
                            let ov = self.editable_filters.clone();
                            self.start_price_check(item.clone(), self.current_mode, Some(ov), ctx, false);
                        }
                        if let Some(url) = &res.trade_url {
                            if ui.button("Open on trade site").clicked() {
                                ctx.open_url(egui::OpenUrl::new_tab(url));
                            }
                        }
                        if ui.button("Add to session").clicked() {
                            let raw = item.raw_text.clone();
                            self.enqueue_session_item(item.clone(), raw.clone(), false);
                            self.apply_result_to_session(&raw, &res);
                            self.set_toast("Saved to session", 2);
                        }
                    });

                    ui.add_space(8.0);

                    // Editable filter table.
                    if !self.editable_filters.is_empty() {
                        ui.label(RichText::new("Filters").strong());
                        egui::Grid::new("filters_grid")
                            .striped(true)
                            .num_columns(5)
                            .spacing([6.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("");
                                ui.label(RichText::new("Mod").strong());
                                ui.label(RichText::new("Val").strong());
                                ui.label(RichText::new("Min").strong());
                                ui.label(RichText::new("Max").strong());
                                ui.end_row();

                                for row in &mut self.editable_filters {
                                    ui.checkbox(&mut row.enabled, "");
                                    let label_short = if row.label.len() > 42 {
                                        format!("{}…", &row.label[..41])
                                    } else {
                                        row.label.clone()
                                    };
                                    ui.label(label_short).on_hover_text(format!("{} [{}]", row.label, row.kind));
                                    ui.label(format!("{:.0}", row.value));

                                    let mut min_v = row.min.unwrap_or(0.0);
                                    if ui
                                        .add(egui::DragValue::new(&mut min_v).speed(1.0).max_decimals(1))
                                        .changed()
                                    {
                                        row.min = (min_v != 0.0).then_some(min_v);
                                    }

                                    let mut max_v = row.max.unwrap_or(0.0);
                                    if ui
                                        .add(egui::DragValue::new(&mut max_v).speed(1.0).max_decimals(1))
                                        .changed()
                                    {
                                        row.max = (max_v != 0.0).then_some(max_v);
                                    }
                                    ui.end_row();
                                }
                            });
                        ui.add_space(8.0);
                    }

                    // Listings table.
                    if !res.listings.is_empty() {
                        ui.label(RichText::new(format!("Listings ({} total matches)", res.search_total)).strong());
                        egui::Grid::new("listings_grid")
                            .striped(true)
                            .num_columns(3)
                            .spacing([12.0, 3.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("Price").strong());
                                ui.label(RichText::new("Age").strong());
                                ui.label(RichText::new("Account").strong());
                                ui.end_row();

                                for l in &res.listings {
                                    let p_txt = match l.price_ex {
                                        Some(ex) => format!(
                                            "{} {} ({})",
                                            l.price_amount,
                                            l.currency,
                                            format_price_short(ex, res.divine_in_ex)
                                        ),
                                        None => format!("{} {}", l.price_amount, l.currency),
                                    };
                                    ui.label(p_txt);
                                    ui.label(format_age(l.indexed));
                                    ui.label(&l.account);
                                    ui.end_row();
                                }
                            });
                    }
                }
            } else {
                ui.add_space(12.0);
                ui.label(
                    RichText::new(format!(
                        "Hover an item in Path of Exile 2 and press {} to check its price.",
                        self.config.hotkey
                    ))
                    .color(Color32::from_rgb(185, 195, 210)),
                );
                ui.label(
                    RichText::new("Or paste item text below to test without the game.")
                        .small()
                        .color(Color32::from_rgb(140, 150, 165)),
                );
            }

            ui.add_space(10.0);
            egui::CollapsingHeader::new("Paste item text").default_open(self.current_item.is_none()).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.paste_buffer)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY)
                        .hint_text("Item Class: ...\nRarity: ..."),
                );
                if let Some(err) = &self.paste_error {
                    ui.colored_label(Color32::from_rgb(240, 100, 100), err);
                }
                if ui.button("Check pasted item").clicked() {
                    let bases = self.engine.base_types();
                    match parse_item_text_with_bases(&self.paste_buffer, &bases) {
                        Ok(item) => {
                            self.start_price_check(item, SearchMode::Standard, None, ctx, true);
                        }
                        Err(err) => {
                            self.paste_error = Some(err.to_string());
                        }
                    }
                }
            });
        });
    }

    fn render_session_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut cap_on = self.capture_enabled.load(Ordering::Relaxed);
        ui.horizontal(|ui| {
            if ui.checkbox(&mut cap_on, "Capture mode").changed() {
                self.capture_enabled.store(cap_on, Ordering::Relaxed);
            }
            ui.label(
                RichText::new(if cap_on {
                    format!("ON ({} to toggle) — Ctrl+Alt+C items in-game", self.config.capture_toggle_hotkey)
                } else {
                    format!("OFF ({} to toggle)", self.config.capture_toggle_hotkey)
                })
                .small()
                .color(if cap_on {
                    Color32::from_rgb(120, 230, 140)
                } else {
                    Color32::from_rgb(160, 165, 180)
                }),
            );
        });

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

        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "Total: {} list  ({} quick)",
                format_price(total_list, self.divine_in_ex),
                format_price_short(total_quick, self.divine_in_ex)
            ))
            .strong()
            .color(Color32::from_rgb(245, 210, 120)),
        );
        ui.label(
            RichText::new(format!(
                "Narrow: {}  •  List: {}  •  Vendor: {}  •  Uncertain: {}",
                n_narrow, n_list, n_vendor, n_uncertain
            ))
            .small(),
        );

        ui.horizontal(|ui| {
            if ui.button("Clear").clicked() {
                self.session_items.clear();
                self.last_export_msg = None;
            }
            if ui.button("Export CSV").clicked() {
                self.export_session_csv();
            }
        });
        if let Some(msg) = &self.last_export_msg {
            ui.label(RichText::new(msg).small().color(Color32::from_rgb(140, 210, 160)));
        }
        ui.separator();

        // Sort descending by list price for display.
        let mut order: Vec<usize> = (0..self.session_items.len()).collect();
        order.sort_by(|&a, &b| {
            let pa = self.session_items[a].list_price_ex.unwrap_or(-1.0);
            let pb = self.session_items[b].list_price_ex.unwrap_or(-1.0);
            pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut run_narrow_for: Option<ParsedItem> = None;
        let mut remove_idx: Option<usize> = None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            if order.is_empty() {
                ui.label("No items in session yet.");
                return;
            }
            for idx in order {
                let e = &self.session_items[idx];
                egui::Frame::new()
                    .fill(Color32::from_rgb(26, 29, 38))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(e.item.display_name())
                                        .strong()
                                        .color(rarity_color(e.item.rarity)),
                                );
                                let sub = match &e.status {
                                    SessionItemStatus::Pending => "Pending".to_string(),
                                    SessionItemStatus::Pricing => "Pricing...".to_string(),
                                    SessionItemStatus::Error(err) => format!("Error: {}", err),
                                    SessionItemStatus::Done => format!(
                                        "{} [{}] — {}",
                                        e.list_price_ex
                                            .map(|v| format_price_short(v, self.divine_in_ex))
                                            .unwrap_or_else(|| "—".to_string()),
                                        e.confidence.label(),
                                        e.recommendation
                                    ),
                                };
                                ui.label(RichText::new(sub).small());
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("✕").clicked() {
                                    remove_idx = Some(idx);
                                }
                                if ui.button("Narrow").clicked() {
                                    run_narrow_for = Some(e.item.clone());
                                }
                            });
                        });
                    });
                ui.add_space(3.0);
            }
        });

        if let Some(idx) = remove_idx {
            self.session_items.remove(idx);
        }
        if let Some(item) = run_narrow_for {
            self.start_price_check(item, SearchMode::Narrow, None, ctx, false);
        }
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("Settings");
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
                ui.label("Price hotkey:");
                ui.text_edit_singleline(&mut self.config.hotkey);
                ui.label(RichText::new("(restart to apply)").small().weak());
            });

            ui.horizontal(|ui| {
                ui.label("Capture toggle:");
                ui.text_edit_singleline(&mut self.config.capture_toggle_hotkey);
                ui.label(RichText::new("(restart to apply)").small().weak());
            });

            ui.separator();
            ui.add(egui::Slider::new(&mut self.config.broad_pct, 40.0..=95.0).text("Broad mod %"));
            ui.add(egui::Slider::new(&mut self.config.standard_pct, 50.0..=100.0).text("Standard mod %"));
            ui.add(egui::Slider::new(&mut self.config.narrow_pct, 60.0..=100.0).text("Narrow mod %"));

            ui.horizontal(|ui| {
                ui.label("Vendor threshold (ex):");
                ui.add(egui::DragValue::new(&mut self.config.vendor_threshold_ex).speed(0.1).range(0.0..=50.0));
            });
            ui.horizontal(|ui| {
                ui.label("Narrow-check threshold (ex):");
                ui.add(egui::DragValue::new(&mut self.config.narrow_threshold_ex).speed(0.5).range(0.0..=500.0));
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

            ui.checkbox(&mut self.config.restore_clipboard, "Restore clipboard after Alt+L");
            ui.checkbox(&mut self.config.hide_on_focus_loss, "Hide overlay on focus loss");
            ui.checkbox(&mut self.config.auto_price_session, "Auto-price session items");

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() {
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
                if ui.button("Refresh prices now").clicked() {
                    self.trigger_market_refresh(true, ctx.clone());
                }
                if self.market_refreshing {
                    ui.spinner();
                }
            });

            if let Some(msg) = &self.settings_msg {
                ui.label(RichText::new(msg).small().color(Color32::from_rgb(150, 220, 170)));
            }

            ui.separator();
            ui.label(RichText::new("Status").strong());
            ui.label(format!("poe.ninja updated: {}", self.ninja_last_update));
            ui.label(format!(
                "Divine Orb: {}",
                self.divine_in_ex
                    .map(|d| format!("{:.1} ex", d))
                    .unwrap_or_else(|| "unknown".to_string())
            ));
            ui.label(format!(
                "Stats loaded: {}  •  poe.ninja items: {}",
                self.stats_count, self.ninja_count
            ));
            ui.label(
                RichText::new("Tip: Set Path of Exile 2 to Windowed Fullscreen for overlay use.")
                    .small()
                    .color(Color32::from_rgb(170, 175, 190)),
            );

            ui.add_space(10.0);
            if ui.button(RichText::new("Quit").color(Color32::from_rgb(245, 110, 110))).clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    }
}

impl eframe::App for OverlayApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.hwnd.load(Ordering::Relaxed) == 0 {
            let found = win::find_window_by_title("PoE2 Price Overlay");
            if found != 0 {
                self.hwnd.store(found, Ordering::Relaxed);
            }
        }
        self.drain_events(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Hide on Esc.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.hide_window(true);
            return;
        }

        // Hide on focus loss (only after we were previously focused).
        let is_focused = ctx.input(|i| i.viewport().focused).unwrap_or(false);
        if self.config.hide_on_focus_loss && self.was_focused && !is_focused {
            self.hide_window(false);
            return;
        }
        self.was_focused = is_focused;

        self.render_top_bar(ui);

        egui::CentralPanel::default().show(ui, |ui| {
            // Optional transient toast banner.
            if let Some((msg, until)) = &self.toast {
                if Instant::now() < *until {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(48, 56, 78))
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.label(RichText::new(msg).small().color(Color32::WHITE));
                        });
                    ui.add_space(4.0);
                } else {
                    self.toast = None;
                }
            }

            match self.active_tab {
                Tab::Item => self.render_item_tab(ui, &ctx),
                Tab::Session => self.render_session_tab(ui, &ctx),
                Tab::Settings => self.render_settings_tab(ui, &ctx),
            }
        });
    }
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(18, 20, 26);
    visuals.panel_fill = Color32::from_rgb(18, 20, 26);
    visuals.override_text_color = Some(Color32::from_rgb(228, 232, 240));
    ctx.set_visuals(visuals);

    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 5.0);
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::proportional(15.0),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::proportional(14.5),
    );
    ctx.set_global_style(style);
}

fn rarity_color(r: Rarity) -> Color32 {
    match r {
        Rarity::Normal => Color32::from_rgb(215, 215, 215),
        Rarity::Magic => Color32::from_rgb(136, 136, 255),
        Rarity::Rare => Color32::from_rgb(255, 255, 119),
        Rarity::Unique => Color32::from_rgb(175, 96, 37),
        Rarity::Currency => Color32::from_rgb(170, 158, 130),
        Rarity::Gem => Color32::from_rgb(27, 162, 155),
        Rarity::Other => Color32::from_rgb(210, 210, 210),
    }
}

fn confidence_color(c: Confidence) -> Color32 {
    match c {
        Confidence::High => Color32::from_rgb(110, 230, 130),
        Confidence::Medium => Color32::from_rgb(245, 205, 95),
        Confidence::Low => Color32::from_rgb(245, 140, 85),
        Confidence::None => Color32::from_rgb(235, 95, 95),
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
