//! 多屏虚拟桌面拓扑枚举与系统深浅色主题检测
//!
//! @description 枚举全部物理显示器（支持负坐标与混合 PerMonitorV2 DPI），并读取 Windows 系统深浅色模式
//! @author Ahxin
//! @date 2026-12-28

use std::mem::size_of;

use ergonkit_core::common::{MonitorInfo, PhysicalRect, STANDARD_DPI};
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use super::raii::{as_pcwstr, to_wide_null};

/// 枚举当前全部在线物理显示器及其工作区、负坐标与有效 DPI
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut results: Vec<MonitorInfo> = Vec::new();
    let ptr = (&mut results as *mut Vec<MonitorInfo>) as isize;
    // SAFETY: enum_monitor_proc 仅在本次同步 EnumDisplayMonitors 调用期间借用 ptr 指向的 Vec
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_monitor_proc), LPARAM(ptr));
    }
    results
}

unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _lprc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: lparam 由 enumerate_monitors 同步传入且指向有效可变的 Vec<MonitorInfo>
    let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorInfo>) };

    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: info.monitorInfo.cbSize 已正确初始化为 MONITORINFOEXW 尺寸
    let ok = unsafe { GetMonitorInfoW(hmonitor, (&mut info.monitorInfo) as *mut _) };
    if ok.as_bool() {
        let mut dpi_x = STANDARD_DPI;
        let mut dpi_y = STANDARD_DPI;
        // SAFETY: hmonitor 为系统回调传入的有效显示器句柄
        let dpi_res = unsafe {
            GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
        };
        let dpi = if dpi_res.is_ok() && dpi_x > 0 {
            dpi_x
        } else {
            STANDARD_DPI
        };

        let end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..end]);

        let rc = info.monitorInfo.rcMonitor;
        let wa = info.monitorInfo.rcWork;
        list.push(MonitorInfo {
            name,
            bounds: PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom),
            work_area: PhysicalRect::new(wa.left, wa.top, wa.right, wa.bottom),
            dpi,
            is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
        });
    }
    BOOL(1)
}

/// 读取当前 Windows 应用主题是否为深色模式（AppsUseLightTheme == 0）
pub fn is_system_dark_mode() -> bool {
    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let mut hkey = HKEY::default();
    // SAFETY: 只读打开当前用户个性化注册表键，读取后立刻 RegCloseKey
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            as_pcwstr(&subkey),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return false;
    }

    let val_name = to_wide_null("AppsUseLightTheme");
    let mut val_type = REG_VALUE_TYPE::default();
    let mut value = 1u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: value 为栈上有效 u32，len 为 4 字节
    let queried = unsafe {
        RegQueryValueExW(
            hkey,
            as_pcwstr(&val_name),
            None,
            Some(&mut val_type),
            Some((&mut value as *mut u32).cast::<u8>()),
            Some(&mut len),
        )
    };
    // SAFETY: hkey 由上方 RegOpenKeyExW 成功打开
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    queried.is_ok() && val_type == REG_DWORD && value == 0
}
