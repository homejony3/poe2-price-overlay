use crate::app::{AppEvent, SessionJob};
use crate::win;
use poe2_price_core::{parse_item_text_with_bases, PriceEngine, SearchMode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

/// Polls clipboard sequence numbers while capture mode is enabled.
/// Immediately computes an instant local estimate and queues live Trade pricing in the background.
pub fn spawn_capture_thread(
    enabled: Arc<AtomicBool>,
    engine_slot: Arc<RwLock<Arc<PriceEngine>>>,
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
                if win::is_poe_item_text(&text) && text != last_text {
                    last_text = text.clone();
                    let eng = engine_slot
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let bases = eng.base_types();
                    if let Ok(item) = parse_item_text_with_bases(&text, &bases) {
                        let id = next_id;
                        next_id += 1;
                        let instant = eng.predict_instant(&item, SearchMode::Standard);
                        let _ = tx.send(AppEvent::SessionQueued {
                            id,
                            item: Box::new(item.clone()),
                            raw_text: text,
                            instant: Box::new(instant),
                        });
                        let _ = session_tx.send(SessionJob { id, item });
                        ctx.request_repaint();
                    }
                }
            }
        }
    });
}
