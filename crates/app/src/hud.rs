use crate::win;
use std::collections::HashMap;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, FrameRect, GetStockObject, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject,
    SetBkMode, SetTextColor, CLEARTYPE_QUALITY, DT_CENTER, DT_SINGLELINE, DT_VCENTER, FW_BOLD,
    NULL_BRUSH, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, PostMessageW,
    RegisterClassW, SetLayeredWindowAttributes, SetTimer, ShowWindow, TranslateMessage,
    LWA_COLORKEY, MSG, SW_HIDE, SW_SHOWNOACTIVATE, WM_DESTROY, WM_PAINT, WM_TIMER, WM_USER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_HUD_INVALIDATE: u32 = WM_USER + 2;
const CHROMA_KEY: COLORREF = rgb(1, 0, 1);

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTier {
    Pending,
    Vendor,
    Sell,
    HighValue,
    Uncertain,
}

#[derive(Debug, Clone)]
pub struct HudBadge {
    pub text: String,
    pub tier: BadgeTier,
    #[allow(dead_code)]
    pub item_name: String,
}

#[derive(Debug, Clone, Copy)]
pub struct InventoryGrid {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl InventoryGrid {
    pub const COLS: i32 = 12;
    pub const ROWS: i32 = 5;

    pub fn from_config_or_auto(left: i32, top: i32, width: i32, height: i32) -> Self {
        if width > 0 && height > 0 {
            Self {
                left,
                top,
                width,
                height,
            }
        } else {
            let (sw, sh) = win::primary_screen_size();
            Self {
                left: (sw as f64 * 0.662).round() as i32,
                top: (sh as f64 * 0.545).round() as i32,
                width: (sw as f64 * 0.318).round() as i32,
                height: (sh as f64 * 0.238).round() as i32,
            }
        }
    }

    pub fn cell_at(&self, x: i32, y: i32) -> Option<(u8, u8)> {
        if self.width <= 0 || self.height <= 0 {
            return None;
        }
        if x < self.left || y < self.top || x >= self.left + self.width || y >= self.top + self.height
        {
            return None;
        }
        let col = ((x - self.left) * Self::COLS / self.width).clamp(0, Self::COLS - 1) as u8;
        let row = ((y - self.top) * Self::ROWS / self.height).clamp(0, Self::ROWS - 1) as u8;
        Some((col, row))
    }

    pub fn cell_rect(&self, col: u8, row: u8) -> RECT {
        let x0 = self.left + (col as i32 * self.width) / Self::COLS;
        let x1 = self.left + ((col as i32 + 1) * self.width) / Self::COLS;
        let y0 = self.top + (row as i32 * self.height) / Self::ROWS;
        let y1 = self.top + ((row as i32 + 1) * self.height) / Self::ROWS;
        RECT {
            left: x0,
            top: y0,
            right: x1,
            bottom: y1,
        }
    }
}

pub struct HudState {
    pub enabled: bool,
    pub capture_mode: bool,
    pub calibration_preview: bool,
    pub grid: InventoryGrid,
    pub badges: HashMap<(u8, u8), HudBadge>,
    pub session_count: usize,
    pub session_total_text: String,
}

#[derive(Clone)]
pub struct HudController {
    state: Arc<Mutex<HudState>>,
    hwnd: Arc<AtomicIsize>,
}

static GLOBAL_HUD: OnceLock<HudController> = OnceLock::new();

impl HudController {
    pub fn new(enabled: bool, grid: InventoryGrid) -> Self {
        Self {
            state: Arc::new(Mutex::new(HudState {
                enabled,
                capture_mode: false,
                calibration_preview: false,
                grid,
                badges: HashMap::new(),
                session_count: 0,
                session_total_text: String::new(),
            })),
            hwnd: Arc::new(AtomicIsize::new(0)),
        }
    }

    pub fn grid(&self) -> InventoryGrid {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).grid
    }

    pub fn is_enabled(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).enabled
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).enabled = enabled;
        self.invalidate();
    }

    pub fn toggle_enabled(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.enabled = !st.enabled;
        let next = st.enabled;
        drop(st);
        self.invalidate();
        next
    }

    pub fn set_capture_mode(&self, on: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .capture_mode = on;
        self.invalidate();
    }

    pub fn set_calibration_preview(&self, on: bool) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .calibration_preview = on;
        self.invalidate();
    }

    pub fn set_grid(&self, grid: InventoryGrid) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).grid = grid;
        self.invalidate();
    }

    pub fn set_badge(&self, cell: (u8, u8), badge: HudBadge) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .badges
            .insert(cell, badge);
        self.invalidate();
    }

    pub fn set_session_summary(&self, count: usize, total_text: String) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.session_count = count;
        st.session_total_text = total_text;
        drop(st);
        self.invalidate();
    }

    pub fn clear_badges(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.badges.clear();
        st.session_count = 0;
        st.session_total_text.clear();
        drop(st);
        self.invalidate();
    }

    pub fn invalidate(&self) {
        let h = self.hwnd.load(Ordering::Relaxed);
        if h != 0 {
            // SAFETY: Triggers asynchronous GDI repaint on the HUD thread.
            unsafe {
                let _ = PostMessageW(win::hwnd_from_isize(h), WM_HUD_INVALIDATE, 0, 0);
            }
        }
    }

    pub fn start_thread(&self) {
        let _ = GLOBAL_HUD.set(self.clone());
        let hwnd_slot = self.hwnd.clone();
        thread::spawn(move || {
            run_hud_loop(hwnd_slot);
        });
    }
}

fn run_hud_loop(hwnd_slot: Arc<AtomicIsize>) {
    let class_name = win::to_wide("PoE2PriceHudClass");
    let win_name = win::to_wide("PoE2 Price HUD");
    let (sw, sh) = win::primary_screen_size();

    // SAFETY: Standard Win32 layered popup window creation on its own dedicated message loop thread.
    unsafe {
        let hinst = GetModuleHandleW(null_mut());
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(hud_wnd_proc);
        wc.hInstance = hinst;
        wc.lpszClassName = class_name.as_ptr();
        let _ = RegisterClassW(&wc);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;

        let hwnd = CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            win_name.as_ptr(),
            WS_POPUP,
            0,
            0,
            sw,
            sh,
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        hwnd_slot.store(win::hwnd_to_isize(hwnd), Ordering::Relaxed);

        let _ = SetLayeredWindowAttributes(hwnd, CHROMA_KEY, 0, LWA_COLORKEY);
        let _ = SetTimer(hwnd, 1, 250, None);
        let _ = ShowWindow(hwnd, SW_HIDE);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_HUD_INVALIDATE => {
            update_hud_visibility(hwnd);
            let _ = InvalidateRect(hwnd, null_mut(), 0);
            0
        }
        WM_TIMER => {
            update_hud_visibility(hwnd);
            0
        }
        WM_PAINT => {
            paint_hud(hwnd);
            0
        }
        WM_DESTROY => 0,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn update_hud_visibility(hwnd: HWND) {
    let Some(ctrl) = GLOBAL_HUD.get() else {
        return;
    };
    let should_show = {
        let st = ctrl.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.calibration_preview {
            true
        } else {
            let poe_active = win::is_poe2(win::foreground_window());
            poe_active && ((st.enabled && !st.badges.is_empty()) || st.capture_mode)
        }
    };

    let currently_visible = win::is_window_visible(win::hwnd_to_isize(hwnd));
    if should_show && !currently_visible {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(hwnd, null_mut(), 0);
    } else if !should_show && currently_visible {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

unsafe fn paint_hud(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut client: RECT = zeroed();
    let _ = GetClientRect(hwnd, &mut client);

    // Clear whole transparent canvas with chroma key color.
    let key_brush = CreateSolidBrush(CHROMA_KEY);
    let _ = FillRect(hdc, &client, key_brush);
    let _ = DeleteObject(key_brush as _);

    let Some(ctrl) = GLOBAL_HUD.get() else {
        let _ = EndPaint(hwnd, &ps);
        return;
    };

    let (enabled, capture_mode, calibration_preview, grid, badges, session_count, total_text) = {
        let st = ctrl.state.lock().unwrap_or_else(|e| e.into_inner());
        (
            st.enabled,
            st.capture_mode,
            st.calibration_preview,
            st.grid,
            st.badges.clone(),
            st.session_count,
            st.session_total_text.clone(),
        )
    };

    let _ = SetBkMode(hdc, TRANSPARENT as i32);
    let font_face = win::to_wide("Segoe UI");
    let badge_font = CreateFontW(
        13,
        0,
        0,
        0,
        FW_BOLD as i32,
        0,
        0,
        0,
        0,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        font_face.as_ptr(),
    );
    let old_font = SelectObject(hdc, badge_font as _);

    // Draw 12x5 calibration grid outline when previewing in Settings.
    if calibration_preview {
        let grid_pen = CreatePen(PS_SOLID, 2, rgb(70, 235, 130));
        let old_pen = SelectObject(hdc, grid_pen as _);
        let null_brush = GetStockObject(NULL_BRUSH);
        let old_brush = SelectObject(hdc, null_brush);

        for c in 0..=InventoryGrid::COLS {
            let x = grid.left + (c * grid.width) / InventoryGrid::COLS;
            let _ = MoveToEx(hdc, x, grid.top, null_mut());
            let _ = LineTo(hdc, x, grid.top + grid.height);
        }
        for r in 0..=InventoryGrid::ROWS {
            let y = grid.top + (r * grid.height) / InventoryGrid::ROWS;
            let _ = MoveToEx(hdc, grid.left, y, null_mut());
            let _ = LineTo(hdc, grid.left + grid.width, y);
        }

        let _ = SelectObject(hdc, old_brush);
        let _ = SelectObject(hdc, old_pen);
        let _ = DeleteObject(grid_pen as _);

        let mut banner = RECT {
            left: grid.left,
            top: (grid.top - 26).max(4),
            right: grid.left + grid.width,
            bottom: (grid.top - 4).max(24),
        };
        draw_pill(
            hdc,
            &banner,
            rgb(18, 28, 22),
            rgb(70, 235, 130),
            rgb(160, 255, 190),
            "Inventory Grid Calibration (12×5)",
        );
        // Sample badge inside cell (0, 0).
        let sample_rect = grid.cell_rect(0, 0);
        draw_cell_badge(hdc, &sample_rect, "12 ex", BadgeTier::HighValue);
        let _ = &mut banner;
    }

    // Status pill above inventory grid while Capture Mode is ON.
    if capture_mode {
        let label = if total_text.is_empty() {
            format!("CAPTURE ON • {} items  (Ctrl+Alt+C scan | Alt+K off)", session_count)
        } else {
            format!(
                "CAPTURE ON • {} items • {}  (Alt+K off)",
                session_count, total_text
            )
        };
        let bar = RECT {
            left: grid.left,
            top: (grid.top - 26).max(4),
            right: (grid.left + grid.width).max(grid.left + 320),
            bottom: (grid.top - 4).max(24),
        };
        draw_pill(
            hdc,
            &bar,
            rgb(20, 24, 34),
            rgb(90, 220, 140),
            rgb(225, 245, 232),
            &label,
        );
    }

    // Draw price badges over checked inventory slots.
    if enabled || calibration_preview {
        for ((col, row), badge) in &badges {
            let cell = grid.cell_rect(*col, *row);
            draw_cell_badge(hdc, &cell, &badge.text, badge.tier);
        }
    }

    let _ = SelectObject(hdc, old_font);
    let _ = DeleteObject(badge_font as _);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn draw_cell_badge(hdc: windows_sys::Win32::Graphics::Gdi::HDC, cell: &RECT, text: &str, tier: BadgeTier) {
    let (bg, border, fg) = match tier {
        BadgeTier::HighValue => (rgb(16, 36, 22), rgb(80, 240, 130), rgb(135, 255, 175)),
        BadgeTier::Sell => (rgb(34, 28, 14), rgb(250, 205, 85), rgb(255, 226, 135)),
        BadgeTier::Vendor => (rgb(32, 18, 18), rgb(195, 105, 105), rgb(225, 155, 155)),
        BadgeTier::Pending | BadgeTier::Uncertain => {
            (rgb(20, 26, 38), rgb(125, 165, 215), rgb(190, 215, 245))
        }
    };

    let ch = (cell.bottom - cell.top).max(16);
    let pill_h = (ch / 2).clamp(16, 22);
    let pill = RECT {
        left: cell.left + 2,
        top: cell.bottom - pill_h - 2,
        right: cell.right - 2,
        bottom: cell.bottom - 2,
    };
    draw_pill(hdc, &pill, bg, border, fg, text);
}

unsafe fn draw_pill(
    hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    rect: &RECT,
    bg: COLORREF,
    border: COLORREF,
    fg: COLORREF,
    text: &str,
) {
    let brush = CreateSolidBrush(bg);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_brush = SelectObject(hdc, brush as _);
    let old_pen = SelectObject(hdc, pen as _);
    let _ = RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, 6, 6);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(brush as _);
    let _ = DeleteObject(pen as _);

    let _ = SetTextColor(hdc, fg);
    let mut r = *rect;
    let wide = win::to_wide(text);
    let _ = DrawTextW(
        hdc,
        wide.as_ptr(),
        (wide.len() - 1) as i32,
        &mut r,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

/// Optional frame helper if ever needed by external callers.
#[allow(dead_code)]
unsafe fn _unused_frame(hdc: windows_sys::Win32::Graphics::Gdi::HDC, r: &RECT) {
    let b = CreateSolidBrush(rgb(0, 255, 0));
    let _ = FrameRect(hdc, r, b);
    let _ = DeleteObject(b as _);
}
