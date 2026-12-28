use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_F11,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::BOOL;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullscreenOutcome {
    AlreadyFullscreen,
    Triggered,
    NotFound,
}

struct SearchCtx {
    needles: Vec<String>,
    found: Option<HWND>,
}

pub fn trigger_beamer_fullscreen(title_hint: Option<&str>) -> FullscreenOutcome {
    let mut needles = Vec::new();
    if let Some(hint) = title_hint {
        let trimmed = hint.trim();
        if !trimmed.is_empty() {
            needles.push(trimmed.to_lowercase());
        }
    }
    needles.push(String::from("beamer-bühne"));
    needles.push(String::from("beamer-buehne"));

    let mut ctx = SearchCtx {
        needles,
        found: None,
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_proc),
            LPARAM(&mut ctx as *mut SearchCtx as isize),
        );
    }

    let Some(hwnd) = ctx.found else {
        return FullscreenOutcome::NotFound;
    };

    if is_window_fullscreen(hwnd) {
        return FullscreenOutcome::AlreadyFullscreen;
    }

    unsafe {
        let prev_fg = GetForegroundWindow();
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        thread::sleep(Duration::from_millis(60));

        send_f11();

        thread::sleep(Duration::from_millis(120));
        if !prev_fg.0.is_null() && prev_fg != hwnd {
            let _ = SetForegroundWindow(prev_fg);
        }
    }

    FullscreenOutcome::Triggered
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..copied as usize]).to_lowercase();
    if ctx.needles.iter().any(|n| title.contains(n)) {
        ctx.found = Some(hwnd);
        return BOOL(0);
    }
    BOOL(1)
}

fn is_window_fullscreen(hwnd: HWND) -> bool {
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon.0.is_null() {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut info).as_bool() {
            return false;
        }
        let rc = info.rcMonitor;
        (rect.left - rc.left).abs() <= 2
            && (rect.top - rc.top).abs() <= 2
            && (rect.right - rc.right).abs() <= 2
            && (rect.bottom - rc.bottom).abs() <= 2
    }
}

unsafe fn send_f11() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_F11,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_F11,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}
