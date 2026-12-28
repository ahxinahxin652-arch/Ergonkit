//! 进程完整性权限（UAC/UIPI）与 Windows 版本探测
//!
//! @description 检测当前进程是否以管理员提权运行，以及准确读取 Windows 10/11 Build 版本号以决定是否启用 Mica 材质与系统圆角
//! @author Ahxin
//! @date 2026-12-28

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD,
    REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::raii::{as_pcwstr, to_wide_null, OwnedHandle};

/// Windows 系统版本信息摘要
#[derive(Debug, Clone)]
pub struct WindowsVersionInfo {
    /// 构建号（Windows 11 起为 >= 22000，Mica DWMSBT_MAINWINDOW 需 >= 22621）
    pub build_number: u32,
    /// 可读版本描述（如 `Windows 11 26H2 (Build 26300.10248)`）
    pub display_text: String,
}

impl WindowsVersionInfo {
    /// 是否支持 Windows 11 22H2+ 官方 Mica 背景材质（DWMWA_SYSTEMBACKDROP_TYPE）
    pub const fn supports_mica(&self) -> bool {
        self.build_number >= 22621
    }

    /// 是否支持 Windows 11 窗口圆角属性（DWMWA_WINDOW_CORNER_PREFERENCE）
    pub const fn supports_rounded_corners(&self) -> bool {
        self.build_number >= 22000
    }
}

/// 查询当前进程是否处于管理员提权态（High IL）
pub fn is_current_process_elevated() -> bool {
    let mut raw_token = windows::Win32::Foundation::HANDLE::default();
    // SAFETY: GetCurrentProcess 返回伪句柄，OpenProcessToken 打开当前进程只读访问令牌，后续交由 OwnedHandle 自动释放
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
    if opened.is_err() {
        return false;
    }
    let Some(token) = OwnedHandle::new(raw_token) else {
        return false;
    };

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len = 0u32;
    // SAFETY: token.raw() 为已打开的有效令牌句柄，elevation 缓冲区尺寸严格匹配 TOKEN_ELEVATION
    let ok = unsafe {
        GetTokenInformation(
            token.raw(),
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast::<c_void>()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned_len,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

/// 读取本机精确 Windows 版本号与 Build 编号
pub fn query_windows_version() -> WindowsVersionInfo {
    let subkey = to_wide_null(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let mut hkey = HKEY::default();
    // SAFETY: 只读打开 HKLM 系统版本注册表键，使用完毕立刻 RegCloseKey
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            as_pcwstr(&subkey),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return WindowsVersionInfo {
            build_number: 0,
            display_text: String::from("Windows (未知版本)"),
        };
    }

    let build_str = read_reg_string(hkey, "CurrentBuildNumber")
        .or_else(|| read_reg_string(hkey, "CurrentBuild"))
        .unwrap_or_default();
    let build_number = build_str.parse::<u32>().unwrap_or(0);
    let display_ver = read_reg_string(hkey, "DisplayVersion").unwrap_or_default();
    let ubr = read_reg_dword(hkey, "UBR").unwrap_or(0);

    // SAFETY: hkey 由上方 RegOpenKeyExW 成功打开，此处配对关闭
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    let family = if build_number >= 22000 {
        "Windows 11"
    } else {
        "Windows 10"
    };
    let display_text = if display_ver.is_empty() {
        format!("{family} (Build {build_number}.{ubr})")
    } else {
        format!("{family} {display_ver} (Build {build_number}.{ubr})")
    };

    WindowsVersionInfo {
        build_number,
        display_text,
    }
}

fn read_reg_string(hkey: HKEY, name: &str) -> Option<String> {
    let wname = to_wide_null(name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut byte_len = 0u32;
    // SAFETY: 首次查询所需字节长度，data 传 None
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            as_pcwstr(&wname),
            None,
            Some(&mut value_type),
            None,
            Some(&mut byte_len),
        )
    };
    if res.is_err() || value_type != REG_SZ || byte_len < 2 {
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    // SAFETY: buf 已按查询得到的 byte_len 分配足够空间
    let res2 = unsafe {
        RegQueryValueExW(
            hkey,
            as_pcwstr(&wname),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut byte_len),
        )
    };
    if res2.is_err() {
        return None;
    }
    let trimmed = buf
        .iter()
        .position(|&c| c == 0)
        .map_or(&buf[..], |pos| &buf[..pos]);
    Some(String::from_utf16_lossy(trimmed))
}

fn read_reg_dword(hkey: HKEY, name: &str) -> Option<u32> {
    let wname = to_wide_null(name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut value = 0u32;
    let mut byte_len = size_of::<u32>() as u32;
    // SAFETY: value 为有效栈上 u32，byte_len 为 4 字节
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            as_pcwstr(&wname),
            None,
            Some(&mut value_type),
            Some((&mut value as *mut u32).cast::<u8>()),
            Some(&mut byte_len),
        )
    };
    if res.is_ok() && value_type == REG_DWORD {
        Some(value)
    } else {
        None
    }
}
