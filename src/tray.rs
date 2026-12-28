use std::process::Command;
use std::sync::OnceLock;
use std::thread;

use tokio::sync::mpsc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MF_SEPARATOR,
    MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP,
    WNDCLASSW,
};
use windows::core::PCWSTR;

const WM_TRAY_ICON: u32 = WM_APP + 1;
const WM_TRAY_QUIT: u32 = WM_APP + 2;

const CMD_OPEN_UI: usize = 1001;
const CMD_DISCONNECT: usize = 1002;
const CMD_QUIT: usize = 1003;

#[derive(Debug, Clone, Copy)]
pub enum TrayAction {
    OpenUi,
    Disconnect,
    Quit,
}

static TRAY_TX: OnceLock<mpsc::UnboundedSender<TrayAction>> = OnceLock::new();
static TRAY_HWND: OnceLock<isize> = OnceLock::new();

pub struct TrayHandle {
    thread: Option<thread::JoinHandle<()>>,
}

impl TrayHandle {
    pub fn shutdown(&mut self) {
        if let Some(&raw) = TRAY_HWND.get() {
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_TRAY_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn spawn_tray() -> (TrayHandle, mpsc::UnboundedReceiver<TrayAction>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let _ = TRAY_TX.set(tx);

    let thread = thread::spawn(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = wide("EduToolsAirPlayTrayClass");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(wide("EduTools AirPlay Connector").as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) else {
            return;
        };

        let _ = TRAY_HWND.set(hwnd.0 as isize);

        let icon = LoadIconW(Some(hinstance.into()), PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: icon,
            ..Default::default()
        };
        let tip = "EduTools AirPlay Connector";
        for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
            *dst = src;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let _ = DestroyWindow(hwnd);
    });

    (TrayHandle { thread: Some(thread) }, rx)
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_ICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            match ev {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    if let Some(tx) = TRAY_TX.get() {
                        let _ = tx.send(TrayAction::OpenUi);
                    }
                }
                WM_RBUTTONUP => {
                    unsafe { show_context_menu(hwnd) };
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            if let Some(tx) = TRAY_TX.get() {
                match cmd {
                    CMD_OPEN_UI => {
                        let _ = tx.send(TrayAction::OpenUi);
                    }
                    CMD_DISCONNECT => {
                        let _ = tx.send(TrayAction::Disconnect);
                    }
                    CMD_QUIT => {
                        let _ = tx.send(TrayAction::Quit);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_TRAY_QUIT => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_UI,
            PCWSTR(wide("Oberfläche öffnen").as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_DISCONNECT,
            PCWSTR(wide("Trennen").as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(wide("Beenden").as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

pub fn open_ui_window(url: &str) {
    let app_arg = format!("--app={url}");
    let edge_candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        "msedge",
    ];
    for edge in edge_candidates {
        if Command::new(edge).arg(&app_arg).spawn().is_ok() {
            return;
        }
    }
    let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
