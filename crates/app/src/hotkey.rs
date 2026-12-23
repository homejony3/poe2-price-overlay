use crate::app::AppEvent;
use crate::hud::HudController;
use crate::win;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Parses human-friendly hotkey strings such as `"Alt+L"` or `"Ctrl+Shift+P"` into `HotKey`.
pub fn parse_hotkey(spec: &str) -> Result<HotKey, String> {
    let normalized = normalize_hotkey_str(spec);
    HotKey::from_str(&normalized)
        .or_else(|_| HotKey::from_str(spec))
        .map_err(|e| format!("Invalid hotkey '{}': {}", spec, e))
}

fn normalize_hotkey_str(spec: &str) -> String {
    let parts: Vec<&str> = spec
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Vec::with_capacity(parts.len());
    for (idx, p) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        if !is_last {
            let low = p.to_ascii_lowercase();
            let norm = match low.as_str() {
                "ctrl" | "control" => "control",
                "alt" => "alt",
                "shift" => "shift",
                "win" | "meta" | "super" => "super",
                other => other,
            };
            out.push(norm.to_string());
        } else if p.len() == 1 && p.chars().all(|c| c.is_ascii_alphabetic()) {
            out.push(format!("Key{}", p.to_ascii_uppercase()));
        } else if p.len() == 1 && p.chars().all(|c| c.is_ascii_digit()) {
            out.push(format!("Digit{}", p));
        } else {
            out.push((*p).to_string());
        }
    }
    out.join("+")
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_hotkey_thread(
    price_hk_id: u32,
    toggle_overlay_hk_id: u32,
    capture_hk_id: u32,
    hud_hk_id: u32,
    hwnd: Arc<AtomicIsize>,
    capture_enabled: Arc<AtomicBool>,
    restore_clipboard: Arc<AtomicBool>,
    hud: HudController,
    tx: Sender<AppEvent>,
    ctx: egui::Context,
) {
    thread::spawn(move || {
        let rx = GlobalHotKeyEvent::receiver();
        while let Ok(event) = rx.recv() {
            if event.state != HotKeyState::Pressed {
                continue;
            }
            if event.id == toggle_overlay_hk_id {
                let oh = win::ensure_hwnd(&hwnd);
                if win::is_window_visible(oh) {
                    win::hide_overlay(oh, None);
                } else {
                    let _ = tx.send(AppEvent::FocusTab(None));
                    win::show_overlay_centered(oh, 490, 620);
                    ctx.request_repaint();
                }
                continue;
            }
            if event.id == capture_hk_id {
                let next = !capture_enabled.load(Ordering::Relaxed);
                capture_enabled.store(next, Ordering::Relaxed);
                hud.set_capture_mode(next);
                let msg = if next {
                    "Capture mode ON — press Ctrl+Alt+C on items in-game"
                } else {
                    "Capture mode OFF"
                };
                let _ = tx.send(AppEvent::Toast(msg.to_string()));
                ctx.request_repaint();
                continue;
            }
            if event.id == hud_hk_id {
                let next = hud.toggle_enabled();
                let _ = tx.send(AppEvent::Toast(
                    if next {
                        "Inventory badges ON"
                    } else {
                        "Inventory badges OFF"
                    }
                    .to_string(),
                ));
                ctx.request_repaint();
                continue;
            }
            if event.id != price_hk_id {
                continue;
            }

            let game_hwnd = win::foreground_window();
            let from_poe2 = win::is_poe2(game_hwnd);
            let cursor = from_poe2.then(win::cursor_pos);
            let mut old_clip: Option<String> = None;

            let item_text = if from_poe2 {
                old_clip = win::read_clipboard_retry();
                let seq_before = win::clipboard_seq();
                thread::sleep(Duration::from_millis(30));
                win::send_ctrl_alt_c();

                let deadline = Instant::now() + Duration::from_millis(600);
                while Instant::now() < deadline {
                    if win::clipboard_seq() != seq_before {
                        break;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                win::read_clipboard_retry()
            } else {
                win::read_clipboard_retry()
            };

            let valid_item = item_text
                .as_deref()
                .map(|t| t.trim_start().starts_with("Item Class:"))
                .unwrap_or(false);

            if valid_item {
                let text = item_text.unwrap();
                let _ = tx.send(AppEvent::PriceCheck {
                    raw_text: text,
                    game_hwnd: if from_poe2 { Some(game_hwnd) } else { None },
                    cursor,
                });
            } else {
                let _ = tx.send(AppEvent::Toast(
                    if from_poe2 {
                        "No item under cursor"
                    } else {
                        "Clipboard does not contain a PoE2 item"
                    }
                    .to_string(),
                ));
            }

            let overlay_hwnd = win::ensure_hwnd(&hwnd);
            win::show_overlay_near_cursor(overlay_hwnd, 490, 620);
            ctx.request_repaint();

            if from_poe2 && restore_clipboard.load(Ordering::Relaxed) {
                if let Some(prev) = old_clip {
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(250));
                        win::write_clipboard_retry(&prev);
                    });
                }
            }
        }
    });
}
