use crate::app::AppEvent;
use crate::win;
use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Polls clipboard sequence numbers while capture mode is enabled.
/// This supports legitimate one-keypress-per-item looting (user presses Ctrl+Alt+C in-game).
pub fn spawn_capture_thread(
    enabled: Arc<AtomicBool>,
    tx: Sender<AppEvent>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        let mut last_seq = win::clipboard_seq();
        let mut last_text = String::new();
        loop {
            thread::sleep(Duration::from_millis(200));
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
                    let _ = tx.send(AppEvent::SessionAdd(text));
                    ctx.request_repaint();
                }
            }
        }
    });
}
