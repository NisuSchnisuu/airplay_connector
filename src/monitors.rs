use std::collections::{HashMap, HashSet};

use rustplay_core::Result;
use rustplay_core::media::capture::{MonitorInfo, list_monitors};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::BOOL;

#[derive(Debug, Clone)]
pub struct DetailedMonitor {
    pub index: u32,
    pub device_name: String,
    pub friendly_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub adapter: String,
}

pub fn list_detailed_monitors() -> Result<Vec<DetailedMonitor>> {
    let base: Vec<MonitorInfo> = list_monitors()?;
    let friendly = friendly_names();
    let primaries = primary_device_names();

    Ok(base
        .into_iter()
        .map(|m| {
            let friendly_name = friendly.get(&m.name).cloned();
            let is_primary = primaries.contains(&m.name);
            DetailedMonitor {
                index: m.index,
                device_name: m.name,
                friendly_name,
                width: m.width,
                height: m.height,
                is_primary,
                adapter: m.adapter,
            }
        })
        .collect())
}

fn wide(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

fn friendly_names() -> HashMap<String, String> {
    let mut names = HashMap::new();
    // SAFETY: Read-only Win32 DisplayConfig enumeration with properly sized structs.
    unsafe {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            .is_err()
        {
            return names;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return names;
        }
        for path in &paths[..path_count as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = path.sourceInfo.adapterId;
            source.header.id = path.sourceInfo.id;

            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target.header.adapterId = path.targetInfo.adapterId;
            target.header.id = path.targetInfo.id;

            if DisplayConfigGetDeviceInfo(&mut source.header) != 0
                || DisplayConfigGetDeviceInfo(&mut target.header) != 0
            {
                continue;
            }
            let name = wide(&target.monitorFriendlyDeviceName);
            if !name.trim().is_empty() {
                names.insert(wide(&source.viewGdiDeviceName), name);
            }
        }
    }
    names
}

fn primary_device_names() -> HashSet<String> {
    let mut primaries = HashSet::new();
    // SAFETY: EnumDisplayMonitors invokes enum_proc synchronously with a valid pointer to primaries.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut primaries as *mut HashSet<String> as isize),
        );
    }
    primaries
}

unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let primaries = unsafe { &mut *(data.0 as *mut HashSet<String>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _ as *mut _) }.as_bool()
        && (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0
    {
        primaries.insert(wide(&info.szDevice));
    }
    BOOL(1)
}
