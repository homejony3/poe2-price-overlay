#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod auth;
mod capture;
mod config;
mod hotkey;
mod icons;
mod session_secret;
mod theme;
mod tray;
mod win;

use app::{AppEvent, OverlayApp, SessionJob};
use config::AppConfig;
use egui_software_backend::{run_app_with_software_backend, SoftwareBackendAppConfiguration};
use global_hotkey::GlobalHotKeyManager;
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

fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../assets/divine_orb.png")).ok()?;
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

fn main() {
    let (config, config_warning) = AppConfig::load_or_create();
    win::set_overlay_size_logical(
        config.overlay_width.round() as i32,
        config.overlay_height.round() as i32,
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .expect("Failed to start tokio runtime");
    let rt_handle = runtime.handle().clone();

    let mut warnings: Vec<_> = config_warning.into_iter().collect();
    let hotkey_manager = match GlobalHotKeyManager::new() {
        Ok(m) => Some(m),
        Err(e) => {
            warnings.push(format!("Global hotkey manager failed: {}", e));
            None
        }
    };

    let price_hk_id = register_hk(&hotkey_manager, &config.hotkey, &mut warnings);
    let toggle_overlay_hk_id = register_hk(
        &hotkey_manager,
        &config.toggle_overlay_hotkey,
        &mut warnings,
    );
    let capture_hk_id = register_hk(
        &hotkey_manager,
        &config.capture_toggle_hotkey,
        &mut warnings,
    );

    let startup_warning = (!warnings.is_empty()).then(|| warnings.join(" | "));
    let hwnd = Arc::new(AtomicIsize::new(0));
    let capture_enabled = Arc::new(AtomicBool::new(false));
    let restore_clipboard = Arc::new(AtomicBool::new(config.restore_clipboard));
    let background_harvest = Arc::new(AtomicBool::new(config.background_harvest));
    let hide_on_focus_loss = Arc::new(AtomicBool::new(config.hide_on_focus_loss));
    let (tx, rx) = mpsc::channel();

    let data_dir = app_data_dir();
    let cache_dir = data_dir.join("cache");
    let obs_path = data_dir.join("data").join("observations.jsonl");
    let poesessid_opt = config.session().map(str::to_owned);
    let trade = Arc::new(
        TradeClient::with_options(Some(cache_dir.clone()), poesessid_opt)
            .expect("Failed to initialize HTTP client"),
    );

    let initial_stats = std::fs::read_to_string(cache_dir.join("stats.json"))
        .ok()
        .and_then(|raw| {
            let mut db = StatDb::from_json_str(&raw).ok()?;
            if let Ok(items_raw) = std::fs::read_to_string(cache_dir.join("items.json")) {
                db.load_base_types_from_items_json(&items_raw);
            }
            if let Ok(static_raw) = std::fs::read_to_string(cache_dir.join("static.json")) {
                db.load_static_images_from_json(&static_raw);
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

    let (sq_tx, sq_rx) = tokio::sync::mpsc::unbounded_channel::<SessionJob>();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("PoE2 Price Overlay")
        .with_decorations(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_inner_size([config.overlay_width, config.overlay_height])
        .with_min_inner_size([480.0_f32, 380.0_f32])
        .with_resizable(true)
        .with_visible(true);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    // Disable 0.0.2 tile cache: set_textures/z-order changes don't invalidate cached tiles, causing text/icon smearing over long sessions.
    let settings = SoftwareBackendAppConfiguration::new()
        .viewport_builder(viewport)
        .caching(false);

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
        background_harvest,
        hide_on_focus_loss,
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
            background_harvest,
            hide_on_focus_loss,
            tx,
            rx,
            startup_warning,
        ) = init_once.take().expect("app factory called once");

        if let Some(mut sq_rx_local) = sq_rx_slot.take() {
            let worker_slot = engine_slot.clone();
            let worker_tx = tx.clone();
            let worker_ctx = ctx.clone();
            rt_handle.spawn(async move {
                while let Some(job) = sq_rx_local.recv().await {
                    let eng = worker_slot
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if !job.item.is_ninja_candidate() {
                        for _ in 0..20 {
                            if eng.seconds_since_user_activity() >= 5
                                && eng.trade.search_spare_tokens() >= 3
                            {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        }
                    }
                    let result = eng.check(job.item, SearchMode::Standard, None).await;
                    let _ = worker_tx.send(AppEvent::SessionPriced {
                        id: job.id,
                        result: Box::new(result),
                    });
                    worker_ctx.request_repaint();
                }
            });
        }

        // Optional background buyout trend harvester (1 slice every 45s when signed in & idle, yields to Alt+E).
        {
            let h_slot = engine_slot.clone();
            let h_flag = background_harvest.clone();
            let h_tx = tx.clone();
            let h_ctx = ctx.clone();
            rt_handle.spawn(async move {
                let mut slice_idx = 0usize;
                let mut pause_until: Option<std::time::Instant> = None;
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(45));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                ticker.tick().await;
                loop {
                    ticker.tick().await;
                    if pause_until.is_some_and(|u| std::time::Instant::now() < u) {
                        continue;
                    }
                    let eng = h_slot.read().unwrap_or_else(|e| e.into_inner()).clone();
                    if !h_flag.load(std::sync::atomic::Ordering::Relaxed) {
                        continue;
                    }
                    if !eng.can_background_harvest() {
                        continue;
                    }
                    match eng.harvest_one_slice(slice_idx).await {
                        Ok((added, total)) => {
                            slice_idx = slice_idx.wrapping_add(1);
                            if added > 0 {
                                let _ = h_tx.send(AppEvent::ObsCountUpdated(total));
                                h_ctx.request_repaint();
                            }
                        }
                        Err(err) => {
                            if err.to_ascii_lowercase().contains("rate")
                                || eng.current_rate_limit_wait().is_some()
                            {
                                pause_until = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_secs(15 * 60),
                                );
                            }
                        }
                    }
                }
            });
        }

        hotkey::spawn_hotkey_thread(
            price_hk_id.unwrap_or(u32::MAX),
            toggle_overlay_hk_id.unwrap_or(u32::MAX - 1),
            capture_hk_id.unwrap_or(u32::MAX - 2),
            hwnd.clone(),
            capture_enabled.clone(),
            restore_clipboard.clone(),
            tx.clone(),
            ctx.clone(),
        );
        capture::spawn_capture_thread(
            capture_enabled.clone(),
            engine_slot.clone(),
            sq_tx.clone(),
            tx.clone(),
            ctx.clone(),
        );
        tray::start_tray_thread(
            hwnd.clone(),
            capture_enabled.clone(),
            tx.clone(),
            ctx.clone(),
        );
        win::spawn_click_outside_thread(hwnd.clone(), hide_on_focus_loss.clone());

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
            background_harvest,
            hide_on_focus_loss,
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

#[cfg(test)]
mod tests {
    use super::load_app_icon;

    #[test]
    fn embedded_divine_orb_icon_loads() {
        let icon = load_app_icon().expect("embedded divine_orb.png should decode");
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
    }
}
