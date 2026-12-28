use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;

use serde::Serialize;
use windows::Win32::Devices::Display::{SDC_APPLY, SDC_TOPOLOGY_EXTEND, SetDisplayConfig};
use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, EnumDisplayMonitors, FillRect, GetDC, GetMonitorInfoW, HBITMAP, HDC,
    HMONITOR, MONITORINFO, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_DESTROY, WM_ERASEBKGND,
    WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{BOOL, GUID, PCWSTR};

use crate::vdd::DisplayRect;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WM_OVERLAY_CLOSE: u32 = WM_APP + 10;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegieSnapshot {
    pub keep_awake: bool,
    pub dnd: bool,
    pub overlay_mode: String,
    pub volume: Option<u32>,
    pub muted: Option<bool>,
    pub has_secondary_screen: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioState {
    pub volume: u32,
    pub muted: bool,
}

struct DndBackup {
    active: bool,
    orig_toast: u32,
    orig_push: u32,
}

struct OverlayState {
    mode: String,
    hwnd: isize,
    thread: Option<thread::JoinHandle<()>>,
}

static KEEP_AWAKE: AtomicBool = AtomicBool::new(false);
static DND_STATE: OnceLock<Mutex<DndBackup>> = OnceLock::new();
static OVERLAY_STATE: OnceLock<Mutex<OverlayState>> = OnceLock::new();
static OVERLAY_BMP: AtomicIsize = AtomicIsize::new(0);

fn dnd_lock() -> &'static Mutex<DndBackup> {
    DND_STATE.get_or_init(|| {
        Mutex::new(DndBackup {
            active: false,
            orig_toast: 1,
            orig_push: 1,
        })
    })
}

fn overlay_lock() -> &'static Mutex<OverlayState> {
    OVERLAY_STATE.get_or_init(|| {
        Mutex::new(OverlayState {
            mode: String::from("off"),
            hwnd: 0,
            thread: None,
        })
    })
}

pub fn snapshot() -> RegieSnapshot {
    let audio = get_system_audio().ok();
    let dnd = dnd_lock().lock().map(|g| g.active).unwrap_or(false);
    let overlay_mode = overlay_lock()
        .lock()
        .map(|g| g.mode.clone())
        .unwrap_or_else(|_| String::from("off"));
    let has_secondary_screen = find_secondary_monitor_rect().is_some();

    RegieSnapshot {
        keep_awake: KEEP_AWAKE.load(Ordering::Relaxed),
        dnd,
        overlay_mode,
        volume: audio.as_ref().map(|a| a.volume),
        muted: audio.as_ref().map(|a| a.muted),
        has_secondary_screen,
    }
}

pub fn shutdown_cleanup() {
    if KEEP_AWAKE.load(Ordering::Relaxed) {
        set_keep_awake(false);
    }
    let dnd_active = dnd_lock().lock().map(|g| g.active).unwrap_or(false);
    if dnd_active {
        let _ = set_do_not_disturb(false);
    }
    let _ = set_beamer_overlay("off", None);
}

pub fn set_keep_awake(enabled: bool) {
    unsafe {
        if enabled {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
        } else {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
    KEEP_AWAKE.store(enabled, Ordering::Relaxed);
}

pub fn display_extend() -> Result<bool, String> {
    let screens = enumerate_monitor_rects();
    if screens.len() >= 2 {
        return Ok(true);
    }
    let ret = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
    if ret != ERROR_SUCCESS.0 as i32 {
        let _ = Command::new("DisplaySwitch.exe")
            .arg("/extend")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    Ok(false)
}

pub fn set_do_not_disturb(enabled: bool) -> Result<bool, String> {
    let toast_subkey = r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
    let push_subkey = r"Software\Microsoft\Windows\CurrentVersion\PushNotifications";
    let toast_val = "NOC_GLOBAL_SETTING_TOASTS_ENABLED";
    let push_val = "ToastEnabled";

    let mut guard = dnd_lock().lock().map_err(|_| String::from("DND lock error"))?;
    if enabled {
        if !guard.active {
            guard.orig_toast = reg_read_dword(toast_subkey, toast_val).unwrap_or(1);
            guard.orig_push = reg_read_dword(push_subkey, push_val).unwrap_or(1);
        }
        reg_write_dword(toast_subkey, toast_val, 0)?;
        reg_write_dword(push_subkey, push_val, 0)?;
        guard.active = true;
    } else {
        let restore_toast = guard.orig_toast;
        let restore_push = guard.orig_push;
        let _ = reg_write_dword(toast_subkey, toast_val, restore_toast);
        let _ = reg_write_dword(push_subkey, push_val, restore_push);
        guard.active = false;
    }
    Ok(guard.active)
}

fn reg_read_dword(subkey: &str, name: &str) -> Option<u32> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = wide(subkey);
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_READ,
            None,
            &mut hkey,
            None,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let name_w = wide(name);
        let mut val: u32 = 0;
        let mut val_size = size_of::<u32>() as u32;
        let mut reg_type = REG_VALUE_TYPE(0);
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut val_size),
        ) == ERROR_SUCCESS;
        let _ = RegCloseKey(hkey);
        ok.then_some(val)
    }
}

fn reg_write_dword(subkey: &str, name: &str, value: u32) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let sub_w = wide(subkey);
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW failed ({})", status.0));
        }
        let name_w = wide(name);
        let bytes = value.to_le_bytes();
        let wstatus = RegSetValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            Some(0),
            REG_DWORD,
            Some(&bytes),
        );
        let _ = RegCloseKey(hkey);
        if wstatus != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW failed ({})", wstatus.0));
        }
    }
    Ok(())
}

pub fn get_system_audio() -> Result<AudioState, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WASAPI enumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("WASAPI default endpoint: {e}"))?;
        let endpoint: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("WASAPI endpoint volume: {e}"))?;
        let level = endpoint
            .GetMasterVolumeLevelScalar()
            .map_err(|e| format!("WASAPI get volume: {e}"))?;
        let muted = endpoint
            .GetMute()
            .map_err(|e| format!("WASAPI get mute: {e}"))?
            .as_bool();
        Ok(AudioState {
            volume: (level * 100.0).round().clamp(0.0, 100.0) as u32,
            muted,
        })
    }
}

pub fn set_system_audio(volume: Option<u32>, muted: Option<bool>) -> Result<AudioState, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WASAPI enumerator: {e}"))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("WASAPI default endpoint: {e}"))?;
        let endpoint: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("WASAPI endpoint volume: {e}"))?;
        if let Some(v) = volume {
            let scalar = (v.min(100) as f32) / 100.0;
            endpoint
                .SetMasterVolumeLevelScalar(scalar, &GUID::zeroed())
                .map_err(|e| format!("WASAPI set volume: {e}"))?;
        }
        if let Some(m) = muted {
            endpoint
                .SetMute(m, &GUID::zeroed())
                .map_err(|e| format!("WASAPI set mute: {e}"))?;
        }
        let level = endpoint
            .GetMasterVolumeLevelScalar()
            .map_err(|e| format!("WASAPI get volume: {e}"))?;
        let cur_muted = endpoint
            .GetMute()
            .map_err(|e| format!("WASAPI get mute: {e}"))?
            .as_bool();
        Ok(AudioState {
            volume: (level * 100.0).round().clamp(0.0, 100.0) as u32,
            muted: cur_muted,
        })
    }
}

pub fn set_beamer_overlay(
    mode: &str,
    preferred_rect: Option<DisplayRect>,
) -> Result<String, String> {
    let normalized = match mode.trim().to_lowercase().as_str() {
        "black" => "black",
        "freeze" => "freeze",
        _ => "off",
    };

    // Always tear down any previous overlay cleanly first.
    close_existing_overlay();

    if normalized == "off" {
        return Ok(String::from("off"));
    }

    let rect = preferred_rect
        .or_else(find_secondary_monitor_rect)
        .ok_or_else(|| String::from("Kein zweiter Bildschirm (Beamer) erkannt"))?;

    let bmp_raw = if normalized == "freeze" {
        capture_rect_bitmap(rect)?
    } else {
        0
    };
    OVERLAY_BMP.store(bmp_raw, Ordering::SeqCst);

    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<isize>();
    let handle = thread::Builder::new()
        .name(String::from("edutools-beamer-overlay"))
        .spawn(move || unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let class_name = wide("EduToolsBeamerOverlayClass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(wide("EduTools Beamer Overlay").as_ptr()),
                WS_POPUP | WS_VISIBLE,
                rect.left,
                rect.top,
                rect.width,
                rect.height,
                None,
                None,
                Some(hinstance.into()),
                None,
            ) else {
                let _ = ready_tx.send(0);
                return;
            };

            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.width,
                rect.height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = ready_tx.send(hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
        })
        .map_err(|e| format!("Overlay-Thread-Fehler: {e}"))?;

    let hwnd_raw = ready_rx.recv().unwrap_or(0);
    if hwnd_raw == 0 {
        free_overlay_bitmap();
        return Err(String::from("Overlay-Fenster konnte nicht erstellt werden"));
    }

    if let Ok(mut guard) = overlay_lock().lock() {
        guard.mode = normalized.to_owned();
        guard.hwnd = hwnd_raw;
        guard.thread = Some(handle);
    }

    Ok(normalized.to_owned())
}

fn close_existing_overlay() {
    let (hwnd_raw, join_handle) = {
        if let Ok(mut guard) = overlay_lock().lock() {
            guard.mode = String::from("off");
            let h = guard.hwnd;
            guard.hwnd = 0;
            (h, guard.thread.take())
        } else {
            (0, None)
        }
    };

    if hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut c_void)),
                WM_OVERLAY_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
    if let Some(t) = join_handle {
        let _ = t.join();
    }
    free_overlay_bitmap();
}

fn free_overlay_bitmap() {
    let old = OVERLAY_BMP.swap(0, Ordering::SeqCst);
    if old != 0 {
        unsafe {
            let _ = DeleteObject(HBITMAP(old as *mut c_void).into());
        }
    }
}

fn capture_rect_bitmap(rect: DisplayRect) -> Result<isize, String> {
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err(String::from("GetDC(screen) fehlgeschlagen"));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmp = CreateCompatibleBitmap(screen_dc, rect.width, rect.height);
        if bmp.0.is_null() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err(String::from("CreateCompatibleBitmap fehlgeschlagen"));
        }
        let old = SelectObject(mem_dc, bmp.into());
        let _ = BitBlt(
            mem_dc,
            0,
            0,
            rect.width,
            rect.height,
            Some(screen_dc),
            rect.left,
            rect.top,
            SRCCOPY,
        );
        let _ = SelectObject(mem_dc, old);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        Ok(bmp.0 as isize)
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let bmp_raw = OVERLAY_BMP.load(Ordering::SeqCst);
            if bmp_raw != 0 {
                let bmp = HBITMAP(bmp_raw as *mut c_void);
                let mem_dc = CreateCompatibleDC(Some(hdc));
                let old = SelectObject(mem_dc, bmp.into());
                let w = ps.rcPaint.right - ps.rcPaint.left;
                let h = ps.rcPaint.bottom - ps.rcPaint.top;
                let _ = BitBlt(
                    hdc,
                    ps.rcPaint.left,
                    ps.rcPaint.top,
                    w,
                    h,
                    Some(mem_dc),
                    ps.rcPaint.left,
                    ps.rcPaint.top,
                    SRCCOPY,
                );
                let _ = SelectObject(mem_dc, old);
                let _ = DeleteDC(mem_dc);
            } else {
                let brush = CreateSolidBrush(COLORREF(0x0000_0000));
                let _ = FillRect(hdc, &ps.rcPaint, brush);
                let _ = DeleteObject(brush.into());
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        },
        WM_OVERLAY_CLOSE | WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn enumerate_monitor_rects() -> Vec<(DisplayRect, bool)> {
    let mut out = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_mon_proc),
            LPARAM(&mut out as *mut Vec<(DisplayRect, bool)> as isize),
        );
    }
    out
}

unsafe extern "system" fn enum_mon_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<(DisplayRect, bool)>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        let is_primary = (info.dwFlags & 1) != 0;
        out.push((
            DisplayRect {
                left: r.left,
                top: r.top,
                width: (r.right - r.left).max(0),
                height: (r.bottom - r.top).max(0),
            },
            is_primary,
        ));
    }
    BOOL(1)
}

fn find_secondary_monitor_rect() -> Option<DisplayRect> {
    enumerate_monitor_rects()
        .into_iter()
        .filter(|(_, primary)| !*primary)
        .max_by_key(|(r, _)| r.left)
        .map(|(r, _)| r)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
