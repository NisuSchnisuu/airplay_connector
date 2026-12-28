use std::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_DISALLOW_PEEK, DWMWA_EXCLUDED_FROM_PEEK, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_F11,
};
use windows::Win32::UI::Shell::{ITaskbarList2, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZESTART, EnumWindows,
    GWL_STYLE, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsIconic, IsWindow, IsWindowVisible, MSG, SW_RESTORE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowWindow,
    TranslateMessage, WINEVENT_OUTOFCONTEXT, WS_CAPTION, WS_THICKFRAME,
};
use windows::core::BOOL;

const SCAN_F11: u16 = 0x57;

#[derive(Debug, Clone)]
pub enum FullscreenOutcome {
    AlreadyFullscreen { matched_title: String },
    Triggered { matched_title: String, verified: bool },
    NotFound,
}

static PROTECTED_HWND: AtomicIsize = AtomicIsize::new(0);
static GUARD_INIT: Once = Once::new();

pub fn clear_protected_beamer() {
    PROTECTED_HWND.store(0, Ordering::Relaxed);
}

struct SearchCtx {
    needles: Vec<String>,
    found: Option<(HWND, String)>,
}

pub fn find_beamer_window(title_hint: Option<&str>) -> Option<(HWND, String)> {
    let mut needles = Vec::new();
    if let Some(hint) = title_hint {
        let trimmed = hint.trim();
        if !trimmed.is_empty() {
            needles.push(trimmed.to_lowercase());
        }
    }
    needles.push(String::from("beamer-b"));
    needles.push(String::from("beamer-bühne"));
    needles.push(String::from("beamer-buehne"));

    let mut ctx = SearchCtx {
        needles,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_beamer_proc),
            LPARAM(&mut ctx as *mut SearchCtx as isize),
        );
    }
    ctx.found
}

pub fn find_regie_window() -> Option<HWND> {
    let mut found: Option<HWND> = None;
    unsafe {
        let _ = EnumWindows(
            Some(enum_regie_proc),
            LPARAM(&mut found as *mut Option<HWND> as isize),
        );
    }
    found
}

pub fn trigger_beamer_fullscreen(title_hint: Option<&str>) -> FullscreenOutcome {
    let prev_fg = unsafe { GetForegroundWindow() };

    // Retry up to 15 x 200ms (3s) so document.title has time to settle after window.open().
    let mut found = None;
    for _ in 0..15 {
        if let Some(hit) = find_beamer_window(title_hint) {
            found = Some(hit);
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }

    let Some((hwnd, matched_title)) = found else {
        return FullscreenOutcome::NotFound;
    };

    // Critical check: a popup sized to full monitor bounds WITH WS_CAPTION / WS_THICKFRAME
    // is NOT true F11 fullscreen!
    let already = !has_window_caption(hwnd) && is_window_monitor_sized(hwnd);

    if already {
        apply_beamer_stealth(hwnd);
        restore_regie_focus(prev_fg, hwnd);
        return FullscreenOutcome::AlreadyFullscreen { matched_title };
    }

    unsafe {
        force_foreground(hwnd);
        thread::sleep(Duration::from_millis(180));
        send_f11();
        thread::sleep(Duration::from_millis(350));
    }

    apply_beamer_stealth(hwnd);
    let verified = !has_window_caption(hwnd);
    restore_regie_focus(prev_fg, hwnd);

    FullscreenOutcome::Triggered {
        matched_title,
        verified,
    }
}

pub fn trigger_beamer_stealth(title_hint: Option<&str>) -> bool {
    for _ in 0..10 {
        if let Some((hwnd, _)) = find_beamer_window(title_hint) {
            apply_beamer_stealth(hwnd);
            return true;
        }
        thread::sleep(Duration::from_millis(180));
    }
    false
}

pub fn focus_regie_window() -> bool {
    if let Some(hwnd) = find_regie_window() {
        unsafe { force_foreground(hwnd) };
        true
    } else {
        false
    }
}

fn restore_regie_focus(prev_fg: HWND, beamer_hwnd: HWND) {
    unsafe {
        if !prev_fg.0.is_null() && prev_fg != beamer_hwnd && IsWindow(Some(prev_fg)).as_bool() {
            force_foreground(prev_fg);
        } else if let Some(regie) = find_regie_window() {
            force_foreground(regie);
        }
    }
}

pub fn apply_beamer_stealth(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }

    // 1. Aero-Peek protection: never fade/hide the Beamer window on taskbar thumbnail hover
    //    or "Show Desktop" peek.
    unsafe {
        let one: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &one as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_DISALLOW_PEEK,
            &one as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );
    }

    // 2. Remove from Windows taskbar & Alt+Tab preview via ITaskbarList2, while explicitly
    //    marking it fullscreen so Windows keeps the taskbar behind the Beamer window.
    apply_taskbar_stealth(hwnd);

    // 3. Protect against Win+D ("Show Desktop") and accidental minimization.
    PROTECTED_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    start_desktop_guard();
}

fn apply_taskbar_stealth(hwnd: HWND) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Ok(tb) = CoCreateInstance::<_, ITaskbarList2>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        {
            if tb.HrInit().is_ok() {
                let _ = tb.DeleteTab(hwnd);
                let _ = tb.MarkFullscreenWindow(hwnd, true);
            }
        }
    }
}

fn start_desktop_guard() {
    GUARD_INIT.call_once(|| {
        let _ = thread::Builder::new()
            .name(String::from("beamer-desktop-guard"))
            .spawn(|| unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let _hook_min = SetWinEventHook(
                    EVENT_SYSTEM_MINIMIZESTART,
                    EVENT_SYSTEM_MINIMIZESTART,
                    None,
                    Some(win_event_min_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let _hook_fg = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(win_event_fg_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });
    });
}

unsafe extern "system" fn win_event_min_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let raw = PROTECTED_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let target = HWND(raw as *mut c_void);
    if !unsafe { IsWindow(Some(target)) }.as_bool() {
        PROTECTED_HWND.store(0, Ordering::Relaxed);
        return;
    }
    if hwnd == target || unsafe { IsIconic(target) }.as_bool() {
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            keep_beamer_visible_no_activate(raw);
        });
    }
}

unsafe extern "system" fn win_event_fg_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let raw = PROTECTED_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let target = HWND(raw as *mut c_void);
    if !unsafe { IsWindow(Some(target)) }.as_bool() {
        PROTECTED_HWND.store(0, Ordering::Relaxed);
        return;
    }
    let mut cls_buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut cls_buf) };
    if len <= 0 {
        return;
    }
    let cls = String::from_utf16_lossy(&cls_buf[..len as usize]);
    if cls == "Progman" || cls == "WorkerW" {
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(35));
            keep_beamer_visible_no_activate(raw);
        });
    }
}

fn keep_beamer_visible_no_activate(raw_hwnd: isize) {
    if raw_hwnd == 0 {
        return;
    }
    let hwnd = HWND(raw_hwnd as *mut c_void);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            PROTECTED_HWND.store(0, Ordering::Relaxed);
            return;
        }
        if IsIconic(hwnd).as_bool() {
            let prev_fg = GetForegroundWindow();
            let _ = ShowWindow(hwnd, SW_RESTORE);
            if !prev_fg.0.is_null() && prev_fg != hwnd && IsWindow(Some(prev_fg)).as_bool() {
                let _ = SetForegroundWindow(prev_fg);
            }
        } else {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        apply_taskbar_stealth(hwnd);
    }
}

pub unsafe fn force_foreground(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let fg = GetForegroundWindow();
        let cur_thread = GetCurrentThreadId();
        let fg_thread = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_thread = GetWindowThreadProcessId(hwnd, None);

        if fg_thread != 0 && fg_thread != cur_thread {
            let _ = AttachThreadInput(cur_thread, fg_thread, true);
        }
        if target_thread != 0 && target_thread != cur_thread {
            let _ = AttachThreadInput(cur_thread, target_thread, true);
        }

        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);

        if target_thread != 0 && target_thread != cur_thread {
            let _ = AttachThreadInput(cur_thread, target_thread, false);
        }
        if fg_thread != 0 && fg_thread != cur_thread {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
    }
}

unsafe extern "system" fn enum_beamer_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let Some(raw_title) = get_window_title(hwnd) else {
        return BOOL(1);
    };
    let lower = raw_title.to_lowercase();
    let matched = ctx.needles.iter().any(|n| lower.contains(n))
        || (lower.contains("edutools") && lower.contains("beamer"));
    if matched {
        ctx.found = Some((hwnd, raw_title));
        return BOOL(0);
    }
    BOOL(1)
}

unsafe extern "system" fn enum_regie_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let found = unsafe { &mut *(lparam.0 as *mut Option<HWND>) };
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let Some(raw_title) = get_window_title(hwnd) else {
        return BOOL(1);
    };
    let lower = raw_title.to_lowercase();
    if lower.contains("edutools") && !lower.contains("beamer") {
        *found = Some(hwnd);
        return BOOL(0);
    }
    BOOL(1)
}

fn get_window_title(hwnd: HWND) -> Option<String> {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..copied as usize]))
    }
}

pub fn has_window_caption(hwnd: HWND) -> bool {
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    (style & (WS_CAPTION.0 | WS_THICKFRAME.0)) != 0
}

fn is_window_monitor_sized(hwnd: HWND) -> bool {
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
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;
        let scr_w = rc.right - rc.left;
        let scr_h = rc.bottom - rc.top;
        win_w >= (scr_w - 6) && win_h >= (scr_h - 6)
    }
}

unsafe fn send_f11() {
    let down = [INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_F11,
                wScan: SCAN_F11,
                ..Default::default()
            },
        },
    }];
    let up = [INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_F11,
                wScan: SCAN_F11,
                dwFlags: KEYEVENTF_KEYUP,
                ..Default::default()
            },
        },
    }];
    unsafe {
        let _ = SendInput(&down, size_of::<INPUT>() as i32);
        thread::sleep(Duration::from_millis(50));
        let _ = SendInput(&up, size_of::<INPUT>() as i32);
    }
}
