use crate::app::{AppEvent, Tab};
use crate::hud::HudController;
use crate::win;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::thread;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DispatchMessageW, GetMessageW, LoadIconW, RegisterClassW, SetForegroundWindow, TrackPopupMenu,
    TranslateMessage, HWND_MESSAGE, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_USER, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_USER + 1;
const TRAY_ICON_ID: u32 = 1;

const CMD_OPEN: usize = 1001;
const CMD_SETTINGS: usize = 1002;
const CMD_TOGGLE_CAPTURE: usize = 1003;
const CMD_TOGGLE_HUD: usize = 1004;
const CMD_CLEAR_BADGES: usize = 1005;
const CMD_QUIT: usize = 1006;

struct TrayContext {
    overlay_hwnd: Arc<AtomicIsize>,
    capture_enabled: Arc<AtomicBool>,
    hud: HudController,
    tx: Sender<AppEvent>,
    egui_ctx: egui::Context,
    tray_hwnd: AtomicIsize,
}

static TRAY_CTX: OnceLock<TrayContext> = OnceLock::new();

pub fn start_tray_thread(
    overlay_hwnd: Arc<AtomicIsize>,
    capture_enabled: Arc<AtomicBool>,
    hud: HudController,
    tx: Sender<AppEvent>,
    egui_ctx: egui::Context,
) {
    let _ = TRAY_CTX.set(TrayContext {
        overlay_hwnd,
        capture_enabled,
        hud,
        tx,
        egui_ctx,
        tray_hwnd: AtomicIsize::new(0),
    });
    thread::spawn(run_tray_loop);
}

pub fn remove_tray_icon() {
    if let Some(tc) = TRAY_CTX.get() {
        let h = tc.tray_hwnd.load(Ordering::Relaxed);
        if h != 0 {
            // SAFETY: Removes registered notification icon cleanly on shutdown.
            unsafe {
                let mut nid: NOTIFYICONDATAW = zeroed();
                nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = win::hwnd_from_isize(h);
                nid.uID = TRAY_ICON_ID;
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
    }
}

fn create_gold_orb_icon() -> windows_sys::Win32::UI::WindowsAndMessaging::HICON {
    // 16x16 32-bit BGRA gold orb + AND mask (all 0 for alpha-like mask, transparent corners via mask).
    let mut xor_bits = [0u8; 16 * 16 * 4];
    let mut and_bits = [0xFFu8; 16 * 2]; // 2 bytes per row (16 bits).
    for y in 0..16i32 {
        for x in 0..16i32 {
            let dx = x as f32 - 7.5;
            let dy = y as f32 - 7.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * 16 + x) * 4) as usize;
            if dist <= 6.8 {
                let bit = 1u8 << (7 - (x % 8));
                let byte_idx = (y * 2 + x / 8) as usize;
                and_bits[byte_idx] &= !bit;
                if dist >= 5.2 {
                    // Dark bronze rim
                    xor_bits[idx] = 40; // B
                    xor_bits[idx + 1] = 105; // G
                    xor_bits[idx + 2] = 160; // R
                    xor_bits[idx + 3] = 255;
                } else {
                    // Warm gold center
                    let glow = ((1.0 - dist / 6.0).clamp(0.0, 1.0) * 60.0) as u8;
                    xor_bits[idx] = 75u8.saturating_add(glow / 2); // B
                    xor_bits[idx + 1] = 185u8.saturating_add(glow); // G
                    xor_bits[idx + 2] = 235u8.saturating_add(glow / 3); // R
                    xor_bits[idx + 3] = 255;
                }
            }
        }
    }
    // SAFETY: Valid 16x16 icon bitmaps; falls back to IDI_APPLICATION if CreateIcon fails.
    unsafe {
        let icon = CreateIcon(null_mut(), 16, 16, 1, 32, and_bits.as_ptr(), xor_bits.as_ptr());
        if !icon.is_null() {
            icon
        } else {
            LoadIconW(null_mut(), IDI_APPLICATION)
        }
    }
}

fn run_tray_loop() {
    let class_name = win::to_wide("PoE2PriceTrayClass");
    let win_name = win::to_wide("PoE2 Price Tray");
    // SAFETY: Message-only Win32 window owning the system tray icon and popup menu.
    unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(tray_wnd_proc);
        wc.hInstance = hinst;
        wc.lpszClassName = class_name.as_ptr();
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            win_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        if let Some(tc) = TRAY_CTX.get() {
            tc.tray_hwnd.store(win::hwnd_to_isize(hwnd), Ordering::Relaxed);
        }

        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = create_gold_orb_icon();

        let tip = win::to_wide("PoE2 Price Overlay — Alt+L check | Alt+O open | Alt+I badges");
        let copy_len = tip.len().min(nid.szTip.len());
        nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY_CALLBACK {
        let ev = (lparam & 0xFFFF) as u32;
        match ev {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                if let Some(tc) = TRAY_CTX.get() {
                    let oh = win::ensure_hwnd(&tc.overlay_hwnd);
                    if win::is_window_visible(oh) {
                        win::hide_overlay(oh, None);
                    } else {
                        let _ = tc.tx.send(AppEvent::FocusTab(None));
                        win::show_overlay_centered(oh, 490, 620);
                        tc.egui_ctx.request_repaint();
                    }
                }
            }
            WM_RBUTTONUP => {
                show_tray_menu(hwnd);
            }
            _ => {}
        }
        return 0;
    }
    if msg == WM_DESTROY {
        remove_tray_icon();
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let Some(tc) = TRAY_CTX.get() else {
        return;
    };
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let cap_on = tc.capture_enabled.load(Ordering::Relaxed);
    let hud_on = tc.hud.is_enabled();

    let s_open = win::to_wide("Open Overlay (Alt+O)");
    let s_settings = win::to_wide("Settings");
    let s_cap = win::to_wide(if cap_on {
        "Capture Mode: ON (Alt+K)"
    } else {
        "Capture Mode: OFF (Alt+K)"
    });
    let s_hud = win::to_wide(if hud_on {
        "Inventory Badges: ON (Alt+I)"
    } else {
        "Inventory Badges: OFF (Alt+I)"
    });
    let s_clear = win::to_wide("Clear Inventory Badges");
    let s_quit = win::to_wide("Quit");

    let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, s_open.as_ptr());
    let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS, s_settings.as_ptr());
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
    let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE_CAPTURE, s_cap.as_ptr());
    let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE_HUD, s_hud.as_ptr());
    let _ = AppendMenuW(menu, MF_STRING, CMD_CLEAR_BADGES, s_clear.as_ptr());
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
    let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, s_quit.as_ptr());

    let (px, py) = win::cursor_pos();
    // Required by Win32 so the popup dismisses properly when clicking outside.
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, px, py, 0, hwnd, null_mut())
        as usize;
    let _ = DestroyMenu(menu);

    let oh = win::ensure_hwnd(&tc.overlay_hwnd);
    match cmd {
        CMD_OPEN => {
            let _ = tc.tx.send(AppEvent::FocusTab(None));
            win::show_overlay_centered(oh, 490, 620);
            tc.egui_ctx.request_repaint();
        }
        CMD_SETTINGS => {
            let _ = tc.tx.send(AppEvent::FocusTab(Some(Tab::Settings)));
            win::show_overlay_centered(oh, 490, 620);
            tc.egui_ctx.request_repaint();
        }
        CMD_TOGGLE_CAPTURE => {
            let next = !tc.capture_enabled.load(Ordering::Relaxed);
            tc.capture_enabled.store(next, Ordering::Relaxed);
            tc.hud.set_capture_mode(next);
            let _ = tc.tx.send(AppEvent::Toast(
                if next {
                    "Capture mode ON — press Ctrl+Alt+C on items in-game"
                } else {
                    "Capture mode OFF"
                }
                .to_string(),
            ));
            tc.egui_ctx.request_repaint();
        }
        CMD_TOGGLE_HUD => {
            let next = tc.hud.toggle_enabled();
            let _ = tc.tx.send(AppEvent::Toast(
                if next {
                    "Inventory badges ON"
                } else {
                    "Inventory badges OFF"
                }
                .to_string(),
            ));
            tc.egui_ctx.request_repaint();
        }
        CMD_CLEAR_BADGES => {
            tc.hud.clear_badges();
            let _ = tc.tx.send(AppEvent::ClearSession);
            tc.egui_ctx.request_repaint();
        }
        CMD_QUIT => {
            remove_tray_icon();
            let _ = tc.tx.send(AppEvent::Quit);
            thread::spawn(|| {
                thread::sleep(std::time::Duration::from_millis(120));
                std::process::exit(0);
            });
        }
        _ => {}
    }
}
