#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod capture;
mod config;
mod hotkey;
mod hud;
mod tray;
mod win;

use app::{AppEvent, OverlayApp, SessionJob};
use config::AppConfig;
use egui_software_backend::{run_app_with_software_backend, SoftwareBackendAppConfiguration};
use global_hotkey::GlobalHotKeyManager;
use hud::{HudController, InventoryGrid};
use poe2_price_core::{
    app_data_dir, KnnPredictor, NinjaPrices, PriceEngine, SearchMode, StatDb, TradeClient,
};
use std::sync::atomic::{AtomicBool, AtomicIsize};
use std::sync::{mpsc, Arc, RwLock};

fn register_hk(
    mgr: &Option<GlobalHotKeyManager>,
    spec: &str,
    warnings: &mut Vec<String>,
) -> Option<u32> {
    let m = mgr.as_ref()?;
    match hotkey::parse_hotkey(spec) {
        Ok(hk) => match m.register(hk) {
            Ok(()) => Some(hk.id()),
            Err(e) => {
                warnings.push(format!("Could not register {}: {}", spec, e));
                None
            }
        },
        Err(e) => {
            warnings.push(e);
            None
        }
    }
}

fn main() {
    let config = AppConfig::load_or_create();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to start tokio runtime");
    let rt_handle = runtime.handle().clone();

    // GlobalHotKeyManager must be created on the main thread (which runs the Win32 message loop).
    let mut warnings = Vec::new();
    let hotkey_manager = match GlobalHotKeyManager::new() {
        Ok(m) => Some(m),
        Err(e) => {
            warnings.push(format!("Global hotkey manager failed: {}", e));
            None
        }
    };

    let price_hk_id = register_hk(&hotkey_manager, &config.hotkey, &mut warnings);
    let toggle_overlay_hk_id =
        register_hk(&hotkey_manager, &config.toggle_overlay_hotkey, &mut warnings);
    let capture_hk_id = register_hk(&hotkey_manager, &config.capture_toggle_hotkey, &mut warnings);
    let hud_hk_id = register_hk(&hotkey_manager, &config.hud_toggle_hotkey, &mut warnings);

    let startup_warning = (!warnings.is_empty()).then(|| warnings.join(" | "));
    let hwnd = Arc::new(AtomicIsize::new(0));
    let capture_enabled = Arc::new(AtomicBool::new(false));
    let restore_clipboard = Arc::new(AtomicBool::new(config.restore_clipboard));
    let (tx, rx) = mpsc::channel();

    // Prepare core pricing engine before UI starts so background capture works even while minimized to tray.
    let data_dir = app_data_dir();
    let cache_dir = data_dir.join("cache");
    let obs_path = data_dir.join("data").join("observations.jsonl");
    let trade = Arc::new(TradeClient::new().expect("Failed to initialize HTTP client"));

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
    let engine_slot = Arc::new(RwLock::new(engine));

    let grid = InventoryGrid::from_config_or_auto(
        config.inv_grid_left,
        config.inv_grid_top,
        config.inv_grid_width,
        config.inv_grid_height,
    );
    let hud = HudController::new(config.hud_enabled, grid);
    hud.start_thread();

    let (sq_tx, sq_rx) = tokio::sync::mpsc::unbounded_channel::<SessionJob>();

    let settings = SoftwareBackendAppConfiguration::new().viewport_builder(
        egui::ViewportBuilder::default()
            .with_title("PoE2 Price Overlay")
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_inner_size([490.0_f32, 620.0_f32])
            .with_min_inner_size([380.0_f32, 400.0_f32])
            .with_resizable(true)
            .with_visible(true),
    );

    let mut init_once = Some((
        config,
        rt_handle.clone(),
        hotkey_manager,
        trade,
        engine_slot,
        sq_tx,
        hwnd,
        capture_enabled,
        restore_clipboard,
        hud,
        tx,
        rx,
        startup_warning,
    ));
    let mut sq_rx_slot = Some(sq_rx);

    let res = run_app_with_software_backend(settings, move |ctx| {
        let (
            config,
            rt_handle,
            hotkey_manager,
            trade,
            engine_slot,
            sq_tx,
            hwnd,
            capture_enabled,
            restore_clipboard,
            hud,
            tx,
            rx,
            startup_warning,
        ) = init_once.take().expect("app factory called once");

        if let Some(mut sq_rx_local) = sq_rx_slot.take() {
            let worker_slot = engine_slot.clone();
            let worker_tx = tx.clone();
            let worker_hud = hud.clone();
            let worker_ctx = ctx.clone();
            rt_handle.spawn(async move {
                while let Some(job) = sq_rx_local.recv().await {
                    let eng = worker_slot
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let narrow_thresh = eng.thresholds.narrow_threshold_ex;
                    let result = eng.check(job.item, SearchMode::Standard, None).await;
                    if let Some(cell) = job.cell {
                        worker_hud.set_badge(cell, app::badge_from_result(&result, narrow_thresh));
                    }
                    let _ = worker_tx.send(AppEvent::SessionPriced {
                        id: job.id,
                        result,
                        cell: job.cell,
                    });
                    worker_ctx.request_repaint();
                }
            });
        }

        hotkey::spawn_hotkey_thread(
            price_hk_id.unwrap_or(u32::MAX),
            toggle_overlay_hk_id.unwrap_or(u32::MAX - 1),
            capture_hk_id.unwrap_or(u32::MAX - 2),
            hud_hk_id.unwrap_or(u32::MAX - 3),
            hwnd.clone(),
            capture_enabled.clone(),
            restore_clipboard.clone(),
            hud.clone(),
            tx.clone(),
            ctx.clone(),
        );
        capture::spawn_capture_thread(
            capture_enabled.clone(),
            engine_slot.clone(),
            hud.clone(),
            sq_tx.clone(),
            tx.clone(),
            ctx.clone(),
        );
        tray::start_tray_thread(
            hwnd.clone(),
            capture_enabled.clone(),
            hud.clone(),
            tx.clone(),
            ctx.clone(),
        );

        OverlayApp::new(
            ctx,
            config,
            rt_handle,
            hotkey_manager,
            trade,
            engine_slot,
            sq_tx,
            hwnd,
            capture_enabled,
            restore_clipboard,
            hud,
            tx,
            rx,
            startup_warning,
        )
    });

    tray::remove_tray_icon();
    if let Err(err) = res {
        eprintln!("PoE2 Price Overlay error: {}", err);
    }
    drop(runtime);
}
