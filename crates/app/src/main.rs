#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod capture;
mod config;
mod hotkey;
mod win;

use app::OverlayApp;
use config::AppConfig;
use eframe::egui;
use global_hotkey::GlobalHotKeyManager;
use std::sync::atomic::{AtomicBool, AtomicIsize};
use std::sync::{mpsc, Arc};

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

    let mut price_hk_id = None;
    let mut capture_hk_id = None;
    if let Some(ref mgr) = hotkey_manager {
        match hotkey::parse_hotkey(&config.hotkey) {
            Ok(hk) => {
                if let Err(e) = mgr.register(hk) {
                    warnings.push(format!("Could not register {}: {}", config.hotkey, e));
                } else {
                    price_hk_id = Some(hk.id());
                }
            }
            Err(e) => warnings.push(e),
        }
        match hotkey::parse_hotkey(&config.capture_toggle_hotkey) {
            Ok(hk) => {
                if let Err(e) = mgr.register(hk) {
                    warnings.push(format!(
                        "Could not register {}: {}",
                        config.capture_toggle_hotkey, e
                    ));
                } else {
                    capture_hk_id = Some(hk.id());
                }
            }
            Err(e) => warnings.push(e),
        }
    }

    let startup_warning = (!warnings.is_empty()).then(|| warnings.join(" | "));
    let hwnd = Arc::new(AtomicIsize::new(0));
    let capture_enabled = Arc::new(AtomicBool::new(false));
    let restore_clipboard = Arc::new(AtomicBool::new(config.restore_clipboard));
    let (tx, rx) = mpsc::channel();

    let viewport = egui::ViewportBuilder::default()
        .with_title("PoE2 Price Overlay")
        .with_decorations(false)
        .with_always_on_top()
        .with_inner_size([480.0, 600.0])
        .with_min_inner_size([380.0, 400.0])
        .with_resizable(true)
        .with_visible(true);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let res = eframe::run_native(
        "PoE2 Price Overlay",
        options,
        Box::new(move |cc| {
            hotkey::spawn_hotkey_thread(
                price_hk_id.unwrap_or(u32::MAX),
                capture_hk_id.unwrap_or(u32::MAX - 1),
                hwnd.clone(),
                capture_enabled.clone(),
                restore_clipboard.clone(),
                tx.clone(),
                cc.egui_ctx.clone(),
            );
            capture::spawn_capture_thread(capture_enabled.clone(), tx.clone(), cc.egui_ctx.clone());

            Ok(Box::new(OverlayApp::new(
                cc,
                config,
                rt_handle,
                hotkey_manager,
                hwnd,
                capture_enabled,
                restore_clipboard,
                tx,
                rx,
                startup_warning,
            )))
        }),
    );

    if let Err(err) = res {
        eprintln!("PoE2 Price Overlay error: {}", err);
    }
    drop(runtime);
}
