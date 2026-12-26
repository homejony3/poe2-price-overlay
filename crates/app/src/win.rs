use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HWND, POINT, RECT,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, SetProcessWorkingSetSize, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LMENU, VK_MBUTTON, VK_MENU,
    VK_RBUTTON, VK_RMENU,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, SendMessageW, SetForegroundWindow, SetWindowPos,
    ShowWindow, HTCAPTION, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    WM_NCLBUTTONDOWN,
};

pub const OVERLAY_WIDTH: i32 = 780;
pub const OVERLAY_HEIGHT: i32 = 660;
pub const COMPARE_PANEL_WIDTH: i32 = 480;

static OVERLAY_LOGICAL_W: AtomicI32 = AtomicI32::new(OVERLAY_WIDTH);
static OVERLAY_LOGICAL_H: AtomicI32 = AtomicI32::new(OVERLAY_HEIGHT);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub fn set_overlay_size_logical(w: i32, h: i32) {
    OVERLAY_LOGICAL_W.store(w.clamp(480, 2000), Ordering::Relaxed);
    OVERLAY_LOGICAL_H.store(h.clamp(380, 1400), Ordering::Relaxed);
}

pub fn overlay_size_logical() -> (i32, i32) {
    (
        OVERLAY_LOGICAL_W.load(Ordering::Relaxed),
        OVERLAY_LOGICAL_H.load(Ordering::Relaxed),
    )
}

pub fn window_dpi_scale(hwnd_val: isize) -> f32 {
    if hwnd_val == 0 {
        return 1.0;
    }
    // SAFETY: Standard Win32 DPI query on a valid HWND.
    let dpi = unsafe { GetDpiForWindow(hwnd_from_isize(hwnd_val)) };
    if dpi >= 72 {
        dpi as f32 / 96.0
    } else {
        1.0
    }
}

pub fn scale_logical_to_physical(
    logical_w: i32,
    logical_h: i32,
    dpi_scale: f32,
    work: (i32, i32, i32, i32),
) -> (i32, i32) {
    let s = if dpi_scale.is_finite() && dpi_scale > 0.5 {
        dpi_scale
    } else {
        1.0
    };
    let max_w = (work.2 - work.0 - 16).max(320);
    let max_h = (work.3 - work.1 - 16).max(280);
    let pw = ((logical_w as f32 * s).round() as i32).clamp(320, max_w);
    let ph = ((logical_h as f32 * s).round() as i32).clamp(280, max_h);
    (pw, ph)
}

static EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_SHOWN_MS: AtomicU64 = AtomicU64::new(0);
static LAST_AUTO_HIDDEN_MS: AtomicU64 = AtomicU64::new(0);
static IS_RESIZING: AtomicBool = AtomicBool::new(false);

pub fn set_resizing(active: bool) {
    IS_RESIZING.store(active, Ordering::Relaxed);
}

pub fn is_resizing() -> bool {
    IS_RESIZING.load(Ordering::Relaxed)
}

pub fn primary_mouse_down() -> bool {
    // SAFETY: Querying standard Win32 virtual key state.
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

pub fn escape_key_down() -> bool {
    // SAFETY: Querying standard Win32 virtual key state.
    unsafe { (GetAsyncKeyState(VK_ESCAPE as i32) as u16 & 0x8000) != 0 }
}

fn monotonic_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

pub fn mark_shown() {
    LAST_SHOWN_MS.store(monotonic_ms(), Ordering::Relaxed);
}

pub fn ms_since_shown() -> u64 {
    monotonic_ms().saturating_sub(LAST_SHOWN_MS.load(Ordering::Relaxed))
}

pub fn ms_since_auto_hidden() -> u64 {
    let last = LAST_AUTO_HIDDEN_MS.load(Ordering::Relaxed);
    if last == 0 {
        u64::MAX
    } else {
        monotonic_ms().saturating_sub(last)
    }
}

pub fn window_rect(hwnd_val: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd_val == 0 {
        return None;
    }
    let mut r = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: Valid HWND and stack RECT pointer.
    let ok = unsafe { GetWindowRect(hwnd_from_isize(hwnd_val), &mut r) };
    if ok != 0 {
        Some((r.left, r.top, r.right, r.bottom))
    } else {
        None
    }
}

pub fn is_point_outside_rect(pt: (i32, i32), rect: (i32, i32, i32, i32)) -> bool {
    pt.0 < rect.0 || pt.0 >= rect.2 || pt.1 < rect.1 || pt.1 >= rect.3
}

pub fn any_mouse_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|&vk| {
        // SAFETY: Querying global key state for standard mouse button virtual keys.
        unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
    })
}

pub fn spawn_click_outside_thread(hwnd: Arc<AtomicIsize>, hide_on_focus_loss: Arc<AtomicBool>) {
    let _ = monotonic_ms();
    let _ = std::thread::Builder::new()
        .name("click-outside-watcher".to_string())
        .spawn(move || {
            let mut prev_down = false;
            let mut prev_esc = false;
            loop {
                let oh = hwnd.load(Ordering::Relaxed);
                if oh == 0 || !is_window_visible(oh) {
                    prev_down = false;
                    prev_esc = false;
                    std::thread::sleep(Duration::from_millis(80));
                    continue;
                }
                let esc_down = escape_key_down();
                if esc_down && !prev_esc && ms_since_shown() >= 150 {
                    set_resizing(false);
                    let restore = if foreground_window() == oh {
                        let poe2 = find_poe2_window();
                        (poe2 != 0 && is_window_visible(poe2)).then_some(poe2)
                    } else {
                        None
                    };
                    hide_overlay(oh, restore);
                    prev_esc = true;
                    prev_down = false;
                    continue;
                }
                prev_esc = esc_down;

                let down = any_mouse_button_down();
                if hide_on_focus_loss.load(Ordering::Relaxed)
                    && !is_resizing()
                    && down
                    && !prev_down
                    && ms_since_shown() >= 300
                {
                    if let Some(rect) = window_rect(oh) {
                        if is_point_outside_rect(cursor_pos(), rect) {
                            LAST_AUTO_HIDDEN_MS.store(monotonic_ms().max(1), Ordering::Relaxed);
                            set_resizing(false);
                            hide_overlay(oh, None);
                        }
                    }
                }
                prev_down = down;
                std::thread::sleep(Duration::from_millis(20));
            }
        });
}

pub fn hwnd_from_isize(val: isize) -> HWND {
    val as HWND
}

pub fn hwnd_to_isize(hwnd: HWND) -> isize {
    hwnd as isize
}

pub fn to_wide(s: &str) -> Vec<u16> {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    w.push(0);
    w
}

pub fn foreground_window() -> isize {
    // SAFETY: Standard Win32 query returning current foreground HWND (or null).
    unsafe { hwnd_to_isize(GetForegroundWindow()) }
}

pub fn find_window_by_title(title: &str) -> isize {
    let wide = to_wide(title);
    // SAFETY: Null-terminated UTF-16 title passed to FindWindowW.
    unsafe { hwnd_to_isize(FindWindowW(std::ptr::null(), wide.as_ptr())) }
}

pub fn find_poe2_window() -> isize {
    let cls = to_wide("POEWindowClass");
    // SAFETY: Null-terminated UTF-16 class name passed to FindWindowW.
    let by_class = unsafe { hwnd_to_isize(FindWindowW(cls.as_ptr(), std::ptr::null())) };
    if by_class != 0 {
        by_class
    } else {
        find_window_by_title("Path of Exile 2")
    }
}

pub fn focus_window(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    // SAFETY: Valid HWND passed to SetForegroundWindow.
    unsafe {
        let _ = SetForegroundWindow(hwnd_from_isize(hwnd_val));
    }
}

pub fn ensure_hwnd(slot: &AtomicIsize) -> isize {
    let cur = slot.load(Ordering::Relaxed);
    if cur != 0 {
        return cur;
    }
    let found = find_window_by_title("PoE2 Price Overlay");
    if found != 0 {
        slot.store(found, Ordering::Relaxed);
    }
    found
}

pub fn is_window_visible(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    // SAFETY: Valid HWND check.
    unsafe { IsWindowVisible(hwnd_from_isize(hwnd_val)) != 0 }
}

pub fn cursor_pos() -> (i32, i32) {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: Valid pointer to stack POINT.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    (pt.x, pt.y)
}

pub fn window_title(hwnd_val: isize) -> String {
    if hwnd_val == 0 {
        return String::new();
    }
    let mut buf = [0u16; 256];
    // SAFETY: Valid buffer pointer and length.
    let len = unsafe {
        GetWindowTextW(
            hwnd_from_isize(hwnd_val),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    if len <= 0 {
        String::new()
    } else {
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn window_class(hwnd_val: isize) -> String {
    if hwnd_val == 0 {
        return String::new();
    }
    let mut buf = [0u16; 256];
    // SAFETY: Valid buffer pointer and length.
    let len = unsafe {
        GetClassNameW(
            hwnd_from_isize(hwnd_val),
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    if len <= 0 {
        String::new()
    } else {
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn is_poe2(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    if window_title(hwnd_val) == "Path of Exile 2" {
        return true;
    }
    window_class(hwnd_val) == "POEWindowClass"
}

pub fn clipboard_seq() -> u32 {
    // SAFETY: No arguments, always safe.
    unsafe { GetClipboardSequenceNumber() }
}

pub fn is_poe_item_text(text: &str) -> bool {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    t.starts_with("Item Class:") || t.starts_with("Rarity:")
}

/// Returns true if the target window's process appears elevated above ours (UIPI would drop SendInput).
pub fn is_target_elevated_above_us(hwnd_val: isize) -> bool {
    if hwnd_val == 0 {
        return false;
    }
    let mut pid: u32 = 0;
    // SAFETY: Valid HWND and stack u32 output pointer.
    unsafe {
        GetWindowThreadProcessId(hwnd_from_isize(hwnd_val), &mut pid);
    }
    if pid == 0 {
        return false;
    }
    // SAFETY: Standard Win32 process handle probe for elevation mismatch detection.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let _ = CloseHandle(h);
        false
    }
}

pub fn send_ctrl_alt_c() {
    let vk_e: VIRTUAL_KEY = 0x45;
    let vk_c: VIRTUAL_KEY = 0x43;
    // Release trigger key `E` first so holding Alt+E never eats or garbles Ctrl+Alt+C.
    let release_e = [key_input(vk_e, true)];
    let downs = [
        key_input(VK_CONTROL, false),
        key_input(VK_MENU, false),
        key_input(vk_c, false),
    ];
    let ups = [
        key_input(vk_c, true),
        key_input(VK_MENU, true),
        key_input(VK_CONTROL, true),
    ];
    // SAFETY: Valid arrays of properly initialized INPUT structs with a short hold so PoE2 catches it.
    unsafe {
        let _ = SendInput(
            release_e.len() as u32,
            release_e.as_ptr(),
            size_of::<INPUT>() as i32,
        );
    }
    std::thread::sleep(Duration::from_millis(8));
    unsafe {
        let _ = SendInput(
            downs.len() as u32,
            downs.as_ptr(),
            size_of::<INPUT>() as i32,
        );
    }
    std::thread::sleep(Duration::from_millis(15));
    unsafe {
        let _ = SendInput(ups.len() as u32, ups.as_ptr(), size_of::<INPUT>() as i32);
    }
}

/// Sends plain Ctrl+C (releasing any held Alt from Alt+E) for items where PoE2 ignores Ctrl+Alt+C.
pub fn send_ctrl_c() {
    let vk_c: VIRTUAL_KEY = 0x43;
    let release_alt = [
        key_input(VK_MENU, true),
        key_input(VK_LMENU, true),
        key_input(VK_RMENU, true),
    ];
    let downs = [key_input(VK_CONTROL, false), key_input(vk_c, false)];
    let ups = [key_input(vk_c, true), key_input(VK_CONTROL, true)];
    // SAFETY: Valid arrays of properly initialized INPUT structs.
    unsafe {
        let _ = SendInput(
            release_alt.len() as u32,
            release_alt.as_ptr(),
            size_of::<INPUT>() as i32,
        );
    }
    std::thread::sleep(Duration::from_millis(10));
    unsafe {
        let _ = SendInput(
            downs.len() as u32,
            downs.as_ptr(),
            size_of::<INPUT>() as i32,
        );
    }
    std::thread::sleep(Duration::from_millis(15));
    unsafe {
        let _ = SendInput(ups.len() as u32, ups.as_ptr(), size_of::<INPUT>() as i32);
    }
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn monitor_work_area(pt: POINT) -> RECT {
    // SAFETY: Valid monitor query and stack MONITORINFO struct.
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dwFlags: 0,
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        mi.rcWork
    }
}

pub fn top_left_overlay_pos(work: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32) {
    let x = (work.0 + 48).clamp(work.0, (work.2 - w).max(work.0));
    let y = (work.1 + 64).clamp(work.1, (work.3 - h).max(work.1));
    (x, y)
}

/// Docks overlay opposite the cursor half (Stash on left -> dock right; Inventory on right -> dock left).
pub fn smart_overlay_pos(work: (i32, i32, i32, i32), cursor_x: i32, w: i32, h: i32) -> (i32, i32) {
    let mid_x = (work.0 + work.2) / 2;
    let x = if cursor_x < mid_x {
        (work.2 - w - 48).clamp(work.0, (work.2 - w).max(work.0))
    } else {
        (work.0 + 48).clamp(work.0, (work.2 - w).max(work.0))
    };
    let y = (work.1 + 64).clamp(work.1, (work.3 - h).max(work.1));
    (x, y)
}

pub fn clamp_overlay_pos(
    cur: (i32, i32),
    work: (i32, i32, i32, i32),
    w: i32,
    h: i32,
) -> (i32, i32) {
    let x = cur.0.clamp(work.0, (work.2 - w).max(work.0));
    let y = cur.1.clamp(work.1, (work.3 - h).max(work.1));
    (x, y)
}

pub fn monitor_work_area_for_point(x: i32, y: i32) -> (i32, i32, i32, i32) {
    let r = monitor_work_area(POINT { x, y });
    (r.left, r.top, r.right, r.bottom)
}

pub fn compute_resized_rect(
    edge: ResizeEdge,
    start_rect: (i32, i32, i32, i32),
    dx: i32,
    dy: i32,
    min_w: i32,
    min_h: i32,
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (mut l, mut t, mut r, mut b) = start_rect;
    match edge {
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => {
            l = (l + dx).clamp(work.0, r - min_w);
        }
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => {
            r = (r + dx).clamp(l + min_w, work.2);
        }
        _ => {}
    }
    match edge {
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => {
            t = (t + dy).clamp(work.1, b - min_h);
        }
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => {
            b = (b + dy).clamp(t + min_h, work.3);
        }
        _ => {}
    }
    (l, t, (r - l).max(min_w), (b - t).max(min_h))
}

pub fn set_window_rect(hwnd_val: isize, x: i32, y: i32, w: i32, h: i32) {
    if hwnd_val == 0 {
        return;
    }
    // SAFETY: Non-modal Win32 resize without stealing focus or copying stale pixels.
    unsafe {
        let _ = SetWindowPos(
            hwnd_from_isize(hwnd_val),
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS,
        );
    }
}

pub fn resize_overlay_keep_pos(hwnd_val: isize, w: i32, h: i32) {
    let Some((cur_l, cur_t, _, _)) = window_rect(hwnd_val) else {
        return;
    };
    let work = monitor_work_area(POINT {
        x: cur_l + 8,
        y: cur_t + 8,
    });
    let (x, y) = clamp_overlay_pos(
        (cur_l, cur_t),
        (work.left, work.top, work.right, work.bottom),
        w,
        h,
    );
    // SAFETY: Valid HWND resized without stealing focus or altering Z-order.
    unsafe {
        let _ = SetWindowPos(
            hwnd_from_isize(hwnd_val),
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS,
        );
    }
}

pub fn show_overlay_smart(hwnd_val: isize, logical_w: i32, logical_h: i32, cursor_x: i32) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = hwnd_from_isize(hwnd_val);
    let (_cx, cy) = cursor_pos();
    let work = monitor_work_area(POINT { x: cursor_x, y: cy });
    let wt = (work.left, work.top, work.right, work.bottom);
    let (w, h) = scale_logical_to_physical(logical_w, logical_h, window_dpi_scale(hwnd_val), wt);
    let (x, y) = smart_overlay_pos(wt, cursor_x, w, h);

    mark_shown();
    // SAFETY: Valid HWND handles passed to Win32 window state APIs without stealing game focus.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
    }
}

#[allow(dead_code)]
pub fn show_overlay_top_left(hwnd_val: isize, logical_w: i32, logical_h: i32) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = hwnd_from_isize(hwnd_val);
    let (cx, cy) = cursor_pos();
    let work = monitor_work_area(POINT { x: cx, y: cy });
    let wt = (work.left, work.top, work.right, work.bottom);
    let (w, h) = scale_logical_to_physical(logical_w, logical_h, window_dpi_scale(hwnd_val), wt);
    let (x, y) = top_left_overlay_pos(wt, w, h);

    mark_shown();
    // SAFETY: Valid HWND handles passed to Win32 window state APIs without stealing game focus.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
    }
}

pub fn show_overlay_centered(hwnd_val: isize, logical_w: i32, logical_h: i32) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = hwnd_from_isize(hwnd_val);
    let (cx, cy) = cursor_pos();
    let work = monitor_work_area(POINT { x: cx, y: cy });
    let wt = (work.left, work.top, work.right, work.bottom);
    let (w, h) = scale_logical_to_physical(logical_w, logical_h, window_dpi_scale(hwnd_val), wt);

    let x = work.left + ((work.right - work.left - w) / 2).max(0);
    let y = work.top + ((work.bottom - work.top - h) / 2).max(0);

    // SAFETY: Valid HWND handles passed to Win32 window state APIs.
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    mark_shown();
}

pub fn hide_overlay(hwnd_val: isize, restore_focus_to: Option<isize>) {
    if hwnd_val == 0 {
        return;
    }
    // SAFETY: Valid HWND handles passed to Win32 window state APIs.
    unsafe {
        let _ = ShowWindow(hwnd_from_isize(hwnd_val), SW_HIDE);
        if let Some(target) = restore_focus_to {
            if target != 0 && target != hwnd_val {
                let _ = SetForegroundWindow(hwnd_from_isize(target));
            }
        }
    }
    trim_working_set();
}

/// Hints Windows to reclaim unused pages (especially right after startup or when hidden to tray).
pub fn trim_working_set() {
    // SAFETY: Standard Win32 working-set trim call on the current process handle.
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

pub fn start_window_drag(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    // SAFETY: Initiates standard native Win32 caption drag on the borderless window.
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd_from_isize(hwnd_val),
            WM_NCLBUTTONDOWN,
            HTCAPTION as usize,
            0,
        );
    }
}

pub fn open_url_browser(url: &str) {
    let op = to_wide("open");
    let target = to_wide(url);
    // SAFETY: Opens URL with default browser without flashing a console window.
    unsafe {
        let _ = ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Reads clipboard text with up to 3 quick retries for transient Win32 clipboard locks.
pub fn read_clipboard_retry() -> Option<String> {
    for attempt in 0..3 {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(txt) = cb.get_text() {
                return Some(txt);
            }
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    None
}

pub fn write_clipboard_retry(text: &str) {
    for attempt in 0..3 {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if cb.set_text(text.to_string()).is_ok() {
                return;
            }
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_overlay_pos, compute_resized_rect, is_point_outside_rect, scale_logical_to_physical,
        smart_overlay_pos, top_left_overlay_pos, ResizeEdge,
    };

    #[test]
    fn compute_resized_rect_anchors_opposite_edges() {
        let start = (100, 100, 900, 700);
        let work = (0, 0, 1920, 1040);
        assert_eq!(
            compute_resized_rect(ResizeEdge::Right, start, 120, 0, 480, 380, work),
            (100, 100, 920, 600)
        );
        assert_eq!(
            compute_resized_rect(ResizeEdge::Left, start, 500, 0, 480, 380, work),
            (420, 100, 480, 600)
        );
        assert_eq!(
            compute_resized_rect(ResizeEdge::BottomRight, start, 2000, 2000, 480, 380, work),
            (100, 100, 1820, 940)
        );
        assert_eq!(
            compute_resized_rect(ResizeEdge::TopLeft, start, -200, -200, 480, 380, work),
            (0, 0, 900, 700)
        );
    }

    #[test]
    fn scale_logical_to_physical_respects_dpi_and_work_area() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(scale_logical_to_physical(780, 660, 1.0, work), (780, 660));
        assert_eq!(scale_logical_to_physical(780, 660, 1.25, work), (975, 825));
        assert_eq!(scale_logical_to_physical(780, 660, 1.5, work), (1170, 990));
        // Clamps to fit within a smaller work area with 16px margin.
        let small = (0, 0, 1000, 700);
        assert_eq!(scale_logical_to_physical(780, 660, 1.5, small), (984, 684));
    }

    #[test]
    fn point_outside_rect_edges() {
        let rect = (100, 200, 500, 600);
        assert!(!is_point_outside_rect((250, 400), rect));
        assert!(!is_point_outside_rect((100, 200), rect));
        assert!(is_point_outside_rect((500, 400), rect));
        assert!(is_point_outside_rect((250, 600), rect));
        assert!(is_point_outside_rect((99, 400), rect));
        assert!(is_point_outside_rect((250, 199), rect));
        assert!(is_point_outside_rect((50, 50), rect));
    }

    #[test]
    fn top_left_overlay_pos_clamping() {
        assert_eq!(top_left_overlay_pos((0, 0, 1920, 1040), 490, 620), (48, 64));
        assert_eq!(
            top_left_overlay_pos((-1920, 0, 0, 1040), 490, 620),
            (-1872, 64)
        );
        assert_eq!(top_left_overlay_pos((0, 0, 500, 630), 490, 620), (10, 10));
        assert_eq!(top_left_overlay_pos((0, 0, 400, 500), 490, 620), (0, 0));
    }

    #[test]
    fn clamp_overlay_pos_keeps_on_screen() {
        assert_eq!(
            clamp_overlay_pos((48, 64), (0, 0, 1920, 1040), 1160, 620),
            (48, 64)
        );
        assert_eq!(
            clamp_overlay_pos((1000, 64), (0, 0, 1920, 1040), 1160, 620),
            (760, 64)
        );
        assert_eq!(
            clamp_overlay_pos((-10, 700), (0, 0, 1920, 1040), 1160, 620),
            (0, 420)
        );
    }

    #[test]
    fn smart_overlay_pos_docks_opposite_cursor_half() {
        let work = (0, 0, 1920, 1040);
        // Cursor on left half (Stash) -> dock right side.
        assert_eq!(
            smart_overlay_pos(work, 300, 780, 660),
            (1920 - 780 - 48, 64)
        );
        // Cursor on right half (Inventory) -> dock left side.
        assert_eq!(smart_overlay_pos(work, 1600, 780, 660), (48, 64));
    }
}
