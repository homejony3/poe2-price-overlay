use crate::app::{AppEvent, SessionJob};
use crate::hud::{BadgeTier, HudBadge, HudController};
use crate::win;
use poe2_price_core::parse_item_text_with_bases;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

/// Polls clipboard sequence numbers while capture mode is enabled.
/// Prices items in the background even when the overlay window is hidden in the tray,
/// and drops Pending badges right onto the hovered inventory cell.
pub fn spawn_capture_thread(
    enabled: Arc<AtomicBool>,
    engine_slot: Arc<RwLock<Arc<poe2_price_core::PriceEngine>>>,
    hud: HudController,
    session_tx: tokio::sync::mpsc::UnboundedSender<SessionJob>,
    tx: Sender<AppEvent>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        let mut last_seq = win::clipboard_seq();
        let mut last_text = String::new();
        let mut next_id = 1_000_000u64;
        loop {
            thread::sleep(Duration::from_millis(180));
            if !enabled.load(Ordering::Relaxed) {
                last_seq = win::clipboard_seq();
                continue;
            }
            let seq = win::clipboard_seq();
            if seq == last_seq {
                continue;
            }
            last_seq = seq;
            if let Some(text) = win::read_clipboard_retry() {
                if text.trim_start().starts_with("Item Class:") && text != last_text {
                    last_text = text.clone();
                    let (cx, cy) = win::cursor_pos();
                    let cell = if win::is_poe2(win::foreground_window()) {
                        hud.grid().cell_at(cx, cy)
                    } else {
                        None
                    };
                    let bases = engine_slot
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .base_types();
                    if let Ok(item) = parse_item_text_with_bases(&text, &bases) {
                        let id = next_id;
                        next_id += 1;
                        if let Some(c) = cell {
                            hud.set_badge(
                                c,
                                HudBadge {
                                    text: "...".to_string(),
                                    tier: BadgeTier::Pending,
                                    item_name: item.display_name(),
                                },
                            );
                        }
                        let _ = tx.send(AppEvent::SessionQueued {
                            id,
                            item: item.clone(),
                            raw_text: text,
                            cell,
                        });
                        let _ = session_tx.send(SessionJob { id, item, cell });
                        ctx.request_repaint();
                    }
                }
            }
        }
    });
}
