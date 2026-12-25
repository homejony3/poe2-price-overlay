use crate::app::AppEvent;
use crate::win;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

static CLIP_RESTORE_GEN: AtomicU64 = AtomicU64::new(0);

/// Parses human-friendly hotkey strings such as `"Alt+E"` or `"Ctrl+Shift+P"` into `HotKey`.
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
    hwnd: Arc<AtomicIsize>,
    capture_enabled: Arc<AtomicBool>,
    restore_clipboard: Arc<AtomicBool>,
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
                    let (w, h) = win::overlay_size_logical();
                    win::show_overlay_centered(oh, w, h);
                    ctx.request_repaint();
                }
                continue;
            }
            if event.id == capture_hk_id {
                let next = !capture_enabled.load(Ordering::Relaxed);
                capture_enabled.store(next, Ordering::Relaxed);
                let msg = if next {
                    "Capture mode ON — press Ctrl+Alt+C on items in-game"
                } else {
                    "Capture mode OFF"
                };
                let _ = tx.send(AppEvent::Toast(msg.to_string()));
                ctx.request_repaint();
                continue;
            }
            if event.id != price_hk_id {
                continue;
            }

            let overlay_hwnd = win::ensure_hwnd(&hwnd);
            let fg = win::foreground_window();
            let (target_poe2, need_refocus_poe2) = if win::is_poe2(fg) {
                (Some(fg), false)
            } else if fg == overlay_hwnd
                && win::window_rect(overlay_hwnd)
                    .map(|rect| win::is_point_outside_rect(win::cursor_pos(), rect))
                    .unwrap_or(true)
            {
                let poe2 = win::find_poe2_window();
                if poe2 != 0 && win::is_window_visible(poe2) {
                    (Some(poe2), true)
                } else {
                    (None, false)
                }
            } else {
                (None, false)
            };

            let press_cursor_x = win::cursor_pos().0;
            let my_clip_gen = CLIP_RESTORE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
            let from_poe2 = target_poe2.is_some();
            let mut old_clip: Option<String> = None;

            let item_text = if let Some(poe2_hwnd) = target_poe2 {
                // Reset auto-hide grace period before focus handoff so focus loss never hides overlay.
                win::mark_shown();
                if need_refocus_poe2 {
                    win::focus_window(poe2_hwnd);
                    thread::sleep(Duration::from_millis(35));
                }
                // Never save stale PoE item text for restoration.
                old_clip = win::read_clipboard_retry().filter(|c| !win::is_poe_item_text(c));
                let seq_before = win::clipboard_seq();
                thread::sleep(Duration::from_millis(12));
                win::send_ctrl_alt_c();

                let mut changed = false;
                let deadline = Instant::now() + Duration::from_millis(180);
                while Instant::now() < deadline {
                    if win::clipboard_seq() != seq_before {
                        changed = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                // Fallback to plain Ctrl+C for currency / items where PoE2 ignores Ctrl+Alt+C.
                if !changed {
                    win::send_ctrl_c();
                    let deadline2 = Instant::now() + Duration::from_millis(250);
                    while Instant::now() < deadline2 {
                        if win::clipboard_seq() != seq_before {
                            changed = true;
                            break;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                }
                if changed {
                    win::read_clipboard_retry()
                } else {
                    None
                }
            } else {
                win::read_clipboard_retry()
            };

            let valid_item = item_text
                .as_deref()
                .map(win::is_poe_item_text)
                .unwrap_or(false);

            if valid_item {
                let text = item_text.unwrap();
                let _ = tx.send(AppEvent::PriceCheck {
                    raw_text: text,
                    game_hwnd: target_poe2,
                });
            } else {
                let elevated = target_poe2.is_some_and(win::is_target_elevated_above_us);
                let _ = tx.send(AppEvent::Toast(
                    if elevated {
                        "PoE 2 is running as Administrator — restart overlay as Admin to price-check"
                    } else if from_poe2 {
                        "No item under cursor"
                    } else {
                        "Clipboard does not contain a PoE2 item"
                    }
                    .to_string(),
                ));
            }

            let (w, h) = win::overlay_size_logical();
            win::show_overlay_smart(overlay_hwnd, w, h, press_cursor_x);
            ctx.request_repaint();

            if from_poe2 && restore_clipboard.load(Ordering::Relaxed) {
                if let Some(prev) = old_clip {
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(250));
                        // Guard against rapid price-checks clobbering a newer clipboard copy.
                        if CLIP_RESTORE_GEN.load(Ordering::SeqCst) == my_clip_gen {
                            win::write_clipboard_retry(&prev);
                        }
                    });
                }
            }
        }
    });
}
