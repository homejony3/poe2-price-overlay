use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_CONTROL, VK_MENU,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowTextW,
    SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
};

pub fn hwnd_from_isize(val: isize) -> HWND {
    val as HWND
}

pub fn hwnd_to_isize(hwnd: HWND) -> isize {
    hwnd as isize
}

pub fn foreground_window() -> isize {
    // SAFETY: Standard Win32 query returning current foreground HWND (or null).
    unsafe { hwnd_to_isize(GetForegroundWindow()) }
}

pub fn find_window_by_title(title: &str) -> isize {
    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);
    // SAFETY: Null-terminated UTF-16 title passed to FindWindowW.
    unsafe { hwnd_to_isize(FindWindowW(std::ptr::null(), wide.as_ptr())) }
}

pub fn window_title(hwnd_val: isize) -> String {
    if hwnd_val == 0 {
        return String::new();
    }
    let mut buf = [0u16; 256];
    // SAFETY: Valid buffer pointer and length.
    let len = unsafe { GetWindowTextW(hwnd_from_isize(hwnd_val), buf.as_mut_ptr(), buf.len() as i32) };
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
    let len = unsafe { GetClassNameW(hwnd_from_isize(hwnd_val), buf.as_mut_ptr(), buf.len() as i32) };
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
    let title = window_title(hwnd_val);
    if title == "Path of Exile 2" {
        return true;
    }
    let cls = window_class(hwnd_val);
    cls == "POEWindowClass"
}

pub fn clipboard_seq() -> u32 {
    // SAFETY: No arguments, always safe.
    unsafe { GetClipboardSequenceNumber() }
}

pub fn send_ctrl_alt_c() {
    let vk_c: VIRTUAL_KEY = 0x43;
    let inputs = [
        key_input(VK_CONTROL, false),
        key_input(VK_MENU, false),
        key_input(vk_c, false),
        key_input(vk_c, true),
        key_input(VK_MENU, true),
        key_input(VK_CONTROL, true),
    ];
    // SAFETY: Valid array of properly initialized INPUT structs.
    unsafe {
        let _ = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        );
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

pub fn show_overlay_near_cursor(hwnd_val: isize, w: i32, h: i32) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = hwnd_from_isize(hwnd_val);
    let mut pt = POINT { x: 200, y: 200 };
    // SAFETY: Valid pointers to stack structs.
    unsafe {
        let _ = GetCursorPos(&mut pt);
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
        let work = mi.rcWork;

        let mut x = pt.x + 20;
        if x + w > work.right {
            x = pt.x - w - 20;
        }
        x = x.clamp(work.left, (work.right - w).max(work.left));

        let mut y = pt.y - 40;
        y = y.clamp(work.top, (work.bottom - h).max(work.top));

        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_SHOWWINDOW);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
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
