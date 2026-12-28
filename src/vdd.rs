use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustplay_core::{Error, Result};
use serde::Serialize;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, CM_PROB, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    DN_DRIVER_LOADED, DN_NEED_RESTART, DN_STARTED, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SPDRP_HARDWAREID,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW,
};
use windows::Win32::Devices::Display::{SDC_APPLY, SDC_TOPOLOGY_EXTEND, SetDisplayConfig};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LPARAM,
    POINTL, RECT,
};
use windows::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_SET_PRIMARY, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION,
    ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC,
    HMONITOR, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{DeviceIoControl, GetOverlappedResultEx, OVERLAPPED};
use windows::Win32::System::Registry::{REG_MULTI_SZ, REG_SZ};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::{BOOL, GUID, PCWSTR};

use crate::monitors;

// From nomi-san/parsec-vdd (BSD-2-Clause): core/parsec-vdd.h
pub const VDD_HARDWARE_ID: &str = "Root\\Parsec\\VDA";
pub const VDD_ADAPTER_GUID: GUID = GUID::from_values(
    0x00b4_1627,
    0x04c4,
    0x429e,
    [0xa2, 0x6e, 0x02, 0x65, 0xcf, 0x50, 0xc8, 0xfa],
);
pub const VDD_CLASS_GUID: GUID = GUID::from_values(
    0x4d36_e968,
    0xe325,
    0x11ce,
    [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18],
);

const VDD_IOCTL_ADD: u32 = 0x0022_e004;
const VDD_IOCTL_REMOVE: u32 = 0x0022_a008;
const VDD_IOCTL_UPDATE: u32 = 0x0022_a00c;
const VDD_IOCTL_VERSION: u32 = 0x0022_e010;

const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(80);
const IOCTL_TIMEOUT_MS: u32 = 5000;
const DISPLAY_WAIT_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug, Clone)]
pub enum VddDriverStatus {
    Ready {
        version_minor: Option<u32>,
        accessible: bool,
        open_error: Option<String>,
    },
    NotInstalled,
    Disabled,
    RestartRequired,
    DriverError(u32),
    Unknown(String),
}

#[derive(Clone, Copy)]
struct SendHandle(isize);

impl SendHandle {
    fn from_handle(h: HANDLE) -> Self {
        Self(h.0 as isize)
    }

    fn as_handle(self) -> HANDLE {
        HANDLE(self.0 as *mut c_void)
    }
}

pub fn query_status() -> VddDriverStatus {
    let dev_status = query_pnp_status();
    match dev_status {
        PnpStatus::Ok => match open_device_handle() {
            Ok(handle) => {
                let version_minor = vdd_io_control(handle, VDD_IOCTL_VERSION, None).ok();
                unsafe {
                    let _ = CloseHandle(handle);
                }
                VddDriverStatus::Ready {
                    version_minor,
                    accessible: true,
                    open_error: None,
                }
            }
            Err(err) => VddDriverStatus::Ready {
                version_minor: None,
                accessible: false,
                open_error: Some(err.to_string()),
            },
        },
        PnpStatus::NotInstalled => VddDriverStatus::NotInstalled,
        PnpStatus::Disabled => VddDriverStatus::Disabled,
        PnpStatus::RestartRequired => VddDriverStatus::RestartRequired,
        PnpStatus::Problem(code) => VddDriverStatus::DriverError(code),
        PnpStatus::Unknown(msg) => VddDriverStatus::Unknown(msg),
    }
}

enum PnpStatus {
    Ok,
    NotInstalled,
    Disabled,
    RestartRequired,
    Problem(u32),
    Unknown(String),
}

fn query_pnp_status() -> PnpStatus {
    unsafe {
        let Ok(dev_info) = SetupDiGetClassDevsW(Some(&VDD_CLASS_GUID), None, None, DIGCF_PRESENT)
        else {
            return PnpStatus::Unknown("SetupDiGetClassDevsW failed".into());
        };
        if dev_info.is_invalid() {
            return PnpStatus::Unknown("invalid HDEVINFO".into());
        }

        let mut result = PnpStatus::NotInstalled;
        let mut index = 0u32;
        loop {
            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(dev_info, index, &mut dev_data).is_err() {
                break;
            }
            index += 1;

            let mut required = 0u32;
            let _ = SetupDiGetDeviceRegistryPropertyW(
                dev_info,
                &dev_data,
                SPDRP_HARDWAREID,
                None,
                None,
                Some(&mut required),
            );
            if required == 0 {
                continue;
            }
            let mut buf = vec![0u8; required as usize];
            let mut reg_type = 0u32;
            if SetupDiGetDeviceRegistryPropertyW(
                dev_info,
                &dev_data,
                SPDRP_HARDWAREID,
                Some(&mut reg_type),
                Some(&mut buf),
                Some(&mut required),
            )
            .is_err()
            {
                continue;
            }
            if reg_type != REG_SZ.0 && reg_type != REG_MULTI_SZ.0 {
                continue;
            }
            let wide: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let matched = wide
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .any(|s| String::from_utf16_lossy(s).eq_ignore_ascii_case(VDD_HARDWARE_ID));
            if !matched {
                continue;
            }

            let mut status_flags = windows::Win32::Devices::DeviceAndDriverInstallation::CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            if CM_Get_DevNode_Status(&mut status_flags, &mut problem, dev_data.DevInst, 0)
                != CR_SUCCESS
            {
                result = PnpStatus::NotInstalled;
                break;
            }
            let raw_flags = status_flags.0;
            if (raw_flags & (DN_DRIVER_LOADED.0 | DN_STARTED.0)) != 0 {
                result = PnpStatus::Ok;
            } else if (raw_flags & DN_NEED_RESTART.0) != 0 {
                result = PnpStatus::RestartRequired;
            } else if problem.0 == 22 {
                result = PnpStatus::Disabled;
            } else if problem.0 != 0 {
                result = PnpStatus::Problem(problem.0);
            } else {
                result = PnpStatus::Unknown(format!("devnode flags=0x{raw_flags:x}"));
            }
            break;
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        result
    }
}

fn open_device_handle() -> Result<HANDLE> {
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            Some(&VDD_ADAPTER_GUID),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )?;
        if dev_info.is_invalid() {
            return Err(Error::protocol(
                "Parsec VDD device interface list is invalid",
            ));
        }

        let mut last_err: Option<Error> = None;
        let mut found_handle: Option<HANDLE> = None;
        let mut idx = 0u32;

        loop {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(
                dev_info,
                None,
                &VDD_ADAPTER_GUID,
                idx,
                &mut iface_data,
            )
            .is_err()
            {
                break;
            }
            idx += 1;

            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required),
                None,
            );
            if required == 0 {
                continue;
            }

            let mut detail_buf = vec![0u64; (required as usize).div_ceil(8)];
            let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = if cfg!(target_pointer_width = "64") { 8 } else { 6 };

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                required,
                None,
                None,
            )
            .is_err()
            {
                continue;
            }

            let path_ptr = std::ptr::addr_of!((*detail_ptr).DevicePath) as *const u16;
            let flags = FILE_ATTRIBUTE_NORMAL
                | FILE_FLAG_NO_BUFFERING
                | FILE_FLAG_OVERLAPPED
                | FILE_FLAG_WRITE_THROUGH;
            match CreateFileW(
                PCWSTR(path_ptr),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            ) {
                Ok(h) if !h.is_invalid() => {
                    found_handle = Some(h);
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    last_err = Some(Error::Windows(e));
                }
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);

        if let Some(h) = found_handle {
            Ok(h)
        } else if let Some(e) = last_err {
            Err(e)
        } else {
            Err(Error::protocol(
                "Parsec Virtual Display Adapter device interface not found (is Root\\Parsec\\VDA installed?)",
            ))
        }
    }
}

fn vdd_io_control(handle: HANDLE, code: u32, input: Option<&[u8]>) -> Result<u32> {
    if handle.is_invalid() {
        return Err(Error::protocol("invalid Parsec VDD handle"));
    }
    let mut in_buf = [0u8; 32];
    if let Some(data) = input {
        let len = data.len().min(in_buf.len());
        in_buf[..len].copy_from_slice(&data[..len]);
    }
    let mut out_val: u32 = 0;

    unsafe {
        let event = CreateEventW(None, true, false, None)?;
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let _ = DeviceIoControl(
            handle,
            code,
            Some(in_buf.as_ptr() as *const c_void),
            in_buf.len() as u32,
            Some(&mut out_val as *mut u32 as *mut c_void),
            size_of::<u32>() as u32,
            None,
            Some(&mut overlapped),
        );
        let mut transferred = 0u32;
        let res = GetOverlappedResultEx(
            handle,
            &overlapped,
            &mut transferred,
            IOCTL_TIMEOUT_MS,
            false,
        );
        let _ = CloseHandle(event);
        res?;
    }
    Ok(out_val)
}

fn vdd_add_display(handle: HANDLE) -> Result<u32> {
    let idx = vdd_io_control(handle, VDD_IOCTL_ADD, None)?;
    let _ = vdd_io_control(handle, VDD_IOCTL_UPDATE, None);
    Ok(idx)
}

fn vdd_remove_display(handle: HANDLE, display_index: u32) {
    // Parsec VDD expects the 16-bit display index in big-endian byte order.
    let be = (display_index as u16).to_be_bytes();
    let _ = vdd_io_control(handle, VDD_IOCTL_REMOVE, Some(&be));
    let _ = vdd_io_control(handle, VDD_IOCTL_UPDATE, None);
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct DisplayRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
struct PhysicalMonitorLayout {
    device_name: String,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    is_primary: bool,
}

fn wide_to_string(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

fn snapshot_physical_layout() -> Vec<PhysicalMonitorLayout> {
    let mut layouts = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_layout_proc),
            LPARAM(&mut layouts as *mut Vec<PhysicalMonitorLayout> as isize),
        );
    }
    layouts
}

unsafe extern "system" fn enum_layout_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let layouts = unsafe { &mut *(data.0 as *mut Vec<PhysicalMonitorLayout>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _ as *mut _) }.as_bool() {
        let r = info.monitorInfo.rcMonitor;
        layouts.push(PhysicalMonitorLayout {
            device_name: wide_to_string(&info.szDevice),
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
            is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
        });
    }
    BOOL(1)
}

fn configure_extended_layout(
    physical: &[PhysicalMonitorLayout],
    vdd_device_name: &str,
    width: u32,
    height: u32,
    refresh_hz: u32,
) -> bool {
    let max_right = physical.iter().map(|m| m.right).max().unwrap_or(1920);

    // 1. Restore all physical monitors to their exact pre-VDD positions,
    //    explicitly pinning the original primary monitor at (0, 0) with CDS_SET_PRIMARY.
    for phys in physical {
        let wide_name: Vec<u16> = phys
            .device_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let has_current = unsafe {
            EnumDisplaySettingsW(PCWSTR(wide_name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
                .as_bool()
        };
        if !has_current {
            continue;
        }
        dm.Anonymous1.Anonymous2.dmPosition = POINTL {
            x: if phys.is_primary { 0 } else { phys.left },
            y: if phys.is_primary { 0 } else { phys.top },
        };
        dm.dmFields |= DM_POSITION;
        let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
        if phys.is_primary {
            flags |= CDS_SET_PRIMARY;
        }
        let res = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(wide_name.as_ptr()),
                Some(&dm),
                None,
                flags,
                None,
            )
        };
        if res != DISP_CHANGE_SUCCESSFUL {
            tracing::debug!(
                "ChangeDisplaySettingsExW(stage) for {} returned {}",
                phys.device_name,
                res.0
            );
        }
    }

    // 2. Stage the new Parsec virtual display to the far right (x = max_right, y = 0),
    //    explicitly NOT primary.
    let wide_vdd: Vec<u16> = vdd_device_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut vdd_dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let _ = unsafe {
        EnumDisplaySettingsW(PCWSTR(wide_vdd.as_ptr()), ENUM_CURRENT_SETTINGS, &mut vdd_dm)
    };
    vdd_dm.dmSize = size_of::<DEVMODEW>() as u16;
    vdd_dm.dmPelsWidth = width;
    vdd_dm.dmPelsHeight = height;
    vdd_dm.dmDisplayFrequency = refresh_hz;
    vdd_dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: max_right, y: 0 };
    vdd_dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_POSITION;

    let stage_vdd = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(wide_vdd.as_ptr()),
            Some(&vdd_dm),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        )
    };
    if stage_vdd != DISP_CHANGE_SUCCESSFUL {
        tracing::warn!(
            "ChangeDisplaySettingsExW(stage) for virtual display {} returned {}",
            vdd_device_name,
            stage_vdd.0
        );
    }

    // 3. Commit all staged display changes atomically.
    let commit = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR::null(),
            None,
            None,
            windows::Win32::Graphics::Gdi::CDS_TYPE(0),
            None,
        )
    };
    commit == DISP_CHANGE_SUCCESSFUL
}

fn ensure_extend_topology() {
    let ret = unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
    if ret != ERROR_SUCCESS.0 as i32 {
        tracing::debug!("SetDisplayConfig(EXTEND) returned {ret}");
    }
}

pub struct VddSession {
    handle: SendHandle,
    display_index: u32,
    pub dxgi_monitor_index: u32,
    pub device_name: String,
    pub rect: DisplayRect,
    stop: Arc<AtomicBool>,
    heartbeat: Option<JoinHandle<()>>,
}

impl VddSession {
    pub fn create(width: u32, height: u32, refresh_hz: u32) -> Result<Self> {
        let physical_before = snapshot_physical_layout();
        let before: HashSet<String> = monitors::list_detailed_monitors()?
            .into_iter()
            .map(|m| m.device_name)
            .collect();

        let handle = open_device_handle()?;
        let display_index = match vdd_add_display(handle) {
            Ok(idx) => idx,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };

        let send_handle = SendHandle::from_handle(handle);
        let stop = Arc::new(AtomicBool::new(false));
        let hb_stop = Arc::clone(&stop);
        let heartbeat = thread::spawn(move || {
            while !hb_stop.load(Ordering::Relaxed) {
                let _ = vdd_io_control(send_handle.as_handle(), VDD_IOCTL_UPDATE, None);
                thread::sleep(HEARTBEAT_INTERVAL);
            }
        });

        let mut session = Self {
            handle: send_handle,
            display_index,
            dxgi_monitor_index: 0,
            device_name: String::new(),
            rect: DisplayRect {
                left: 0,
                top: 0,
                width: width as i32,
                height: height as i32,
            },
            stop,
            heartbeat: Some(heartbeat),
        };

        tracing::info!(
            "Parsec VDD display added (vdd_index={display_index}); waiting for Windows display stack..."
        );

        let start = Instant::now();
        let deadline = start + DISPLAY_WAIT_TIMEOUT;
        let mut extend_forced = false;
        let mut found = None;
        while Instant::now() < deadline {
            if let Ok(list) = monitors::list_detailed_monitors() {
                if let Some(new_mon) = list
                    .iter()
                    .find(|m| !before.contains(&m.device_name))
                    .or_else(|| {
                        list.iter().find(|m| {
                            m.friendly_name
                                .as_deref()
                                .is_some_and(|n| n.to_lowercase().contains("parsec"))
                                || m.adapter.to_lowercase().contains("parsec")
                        })
                    })
                {
                    found = Some(new_mon.clone());
                    break;
                }
            }
            if !extend_forced && start.elapsed() >= Duration::from_millis(1200) {
                ensure_extend_topology();
                extend_forced = true;
            }
            thread::sleep(Duration::from_millis(150));
        }

        let Some(new_mon) = found else {
            return Err(Error::protocol(
                "Virtual Parsec display did not appear in DXGI within timeout",
            ));
        };

        tracing::info!(
            "Virtual display appeared: index={} name={} ({}x{}, primary={}) adapter={}",
            new_mon.index,
            new_mon.device_name,
            new_mon.width,
            new_mon.height,
            new_mon.is_primary,
            new_mon.adapter
        );

        // Always enforce that the original physical primary stays Primary at (0,0)
        // and the new Parsec display is non-primary on the right at width x height @ refresh_hz.
        if configure_extended_layout(
            &physical_before,
            &new_mon.device_name,
            width,
            height,
            refresh_hz,
        ) {
            tracing::info!(
                "Enforced extended layout: original primary preserved, {} positioned right ({width}x{height}@{refresh_hz}Hz, non-primary)",
                new_mon.device_name
            );
            thread::sleep(Duration::from_millis(350));
        } else {
            tracing::warn!(
                "Could not commit extended layout for {}; continuing with current display settings",
                new_mon.device_name
            );
        }

        // Re-query DXGI index and exact Win32 desktop rect after layout commit.
        let final_mon = monitors::list_detailed_monitors()?
            .into_iter()
            .find(|m| m.device_name == new_mon.device_name)
            .unwrap_or(new_mon);

        let fallback_left = physical_before.iter().map(|m| m.right).max().unwrap_or(1920);
        let final_rect = snapshot_physical_layout()
            .into_iter()
            .find(|m| m.device_name == final_mon.device_name)
            .map(|m| DisplayRect {
                left: m.left,
                top: m.top,
                width: (m.right - m.left).max(0),
                height: (m.bottom - m.top).max(0),
            })
            .unwrap_or(DisplayRect {
                left: fallback_left,
                top: 0,
                width: final_mon.width as i32,
                height: final_mon.height as i32,
            });

        tracing::info!(
            "Final virtual display: index={} name={} ({}x{}, primary={}, rect={}x{}+{}+{})",
            final_mon.index,
            final_mon.device_name,
            final_mon.width,
            final_mon.height,
            final_mon.is_primary,
            final_rect.width,
            final_rect.height,
            final_rect.left,
            final_rect.top
        );

        session.dxgi_monitor_index = final_mon.index;
        session.device_name = final_mon.device_name;
        session.rect = final_rect;
        Ok(session)
    }

    pub fn vdd_index(&self) -> u32 {
        self.display_index
    }
}

impl Drop for VddSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(hb) = self.heartbeat.take() {
            let _ = hb.join();
        }
        let h = self.handle.as_handle();
        if !h.is_invalid() {
            tracing::info!(
                "Removing virtual Parsec display (vdd_index={}, device={})...",
                self.display_index,
                self.device_name
            );
            vdd_remove_display(h, self.display_index);
            unsafe {
                let _ = CloseHandle(h);
            }
            self.handle = SendHandle(INVALID_HANDLE_VALUE.0 as isize);
        }
    }
}
