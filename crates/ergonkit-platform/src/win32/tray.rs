//! 系统托盘常驻图标与顶层「全局暂停」快捷菜单
//!
//! @description 封装 Shell_NotifyIconW 托盘驻留、TaskbarCreated 自动重建，以及包含顶层一键「全局暂停」的原生右键菜单
//! @author Ahxin
//! @date 2026-12-28

use std::mem::size_of;

use ergonkit_core::common::{ErgonError, ErgonResult};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, GetCursorPos, LoadIconW, LoadImageW, PostMessageW,
    SetForegroundWindow, TrackPopupMenu, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE,
    LR_SHARED, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

use super::raii::{as_pcwstr, to_wide_null, OwnedMenu};

/// 托盘回调自定义窗口消息 ID
pub const WM_TRAY_CALLBACK: u32 = WM_APP + 10;

/// 托盘图标固定标识
const TRAY_ICON_UID: u32 = 1;

/// 托盘菜单命令枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum TrayMenuCommand {
    /// 顶层一键「全局暂停（同时挂起手势与连点）」
    ToggleGlobalPause = 2001,
    /// 打开原生设置窗口
    OpenSettings = 2002,
    /// 一键导出三维度诊断快照
    ExportDiagnostics = 2003,
    /// 打开 .logs/ 目录
    OpenLogsFolder = 2004,
    /// 安全退出 Ergonkit
    ExitApp = 2005,
    /// 立即发起普通截图
    StartScreenshot = 2010,
    /// 从系统剪贴板直接生成桌面贴图
    PinFromClipboard = 2011,
    /// 一键解除全部贴图的鼠标穿透（防贴图点不到无法关闭）
    DisableAllPinClickThrough = 2012,
    /// 一键关闭全部桌面贴图
    CloseAllPins = 2013,
    /// 立即发起快速截图（选区松手即复制）
    StartQuickScreenshot = 2014,
}

impl TrayMenuCommand {
    pub const fn from_raw(id: usize) -> Option<Self> {
        match id {
            2001 => Some(Self::ToggleGlobalPause),
            2002 => Some(Self::OpenSettings),
            2003 => Some(Self::ExportDiagnostics),
            2004 => Some(Self::OpenLogsFolder),
            2005 => Some(Self::ExitApp),
            2010 => Some(Self::StartScreenshot),
            2011 => Some(Self::PinFromClipboard),
            2012 => Some(Self::DisableAllPinClickThrough),
            2013 => Some(Self::CloseAllPins),
            2014 => Some(Self::StartQuickScreenshot),
            _ => None,
        }
    }
}

/// 系统托盘宿主（Drop 时自动执行 NIM_DELETE 清理残影图标）
///
/// @description 监听全局暂停态以实时更新托盘悬停提示，并在资源管理器重启时自动重建图标
/// @author Ahxin
/// @date 2026-12-28
pub struct TrayHost {
    hwnd: HWND,
    icon: HICON,
    added: bool,
    paused: bool,
    active_pins: usize,
    click_through_pins: usize,
    capture_hotkey_label: String,
    quick_capture_hotkey_label: String,
    pin_hotkey_label: String,
}

impl TrayHost {
    /// 在系统托盘创建 Ergonkit 图标
    pub fn create(hwnd: HWND, initial_paused: bool) -> ErgonResult<Self> {
        let icon = load_embedded_app_icon();
        let mut host = Self {
            hwnd,
            icon,
            added: false,
            paused: initial_paused,
            active_pins: 0,
            click_through_pins: 0,
            capture_hotkey_label: String::from("F1"),
            quick_capture_hotkey_label: String::from("Shift+F1"),
            pin_hotkey_label: String::from("F3"),
        };
        host.add_to_tray()?;
        Ok(host)
    }

    /// 同步活跃贴图总数与鼠标穿透贴图数（供右键菜单动态展示防锁死恢复入口）
    pub fn set_pin_counts(&mut self, active_pins: usize, click_through_pins: usize) {
        self.active_pins = active_pins;
        self.click_through_pins = click_through_pins;
    }

    /// 同步截图相关全局热键显示文案，确保托盘右键菜单实时反映用户最新快捷键设置
    pub fn set_hotkey_labels(&mut self, capture: String, quick_capture: String, pin: String) {
        self.capture_hotkey_label = capture;
        self.quick_capture_hotkey_label = quick_capture;
        self.pin_hotkey_label = pin;
    }

    /// 向系统托盘注册图标（亦用于 TaskbarCreated 后自动自愈重建）
    pub fn add_to_tray(&mut self) -> ErgonResult<()> {
        let data = self.build_notify_data();
        // SAFETY: data.cbSize 与字段完整初始化，hwnd 为有效消息宿主窗
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
        if !ok.as_bool() {
            return Err(ErgonError::platform(
                "Shell_NotifyIconW(NIM_ADD)",
                None,
                "添加系统托盘图标失败",
            ));
        }
        self.added = true;
        Ok(())
    }

    /// 同步全局暂停状态并刷新托盘提示文案
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if self.added {
            let data = self.build_notify_data();
            // SAFETY: 更新已添加的托盘图标悬停提示
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
            }
        }
    }

    /// 弹出托盘右键菜单（顶层为一键「全局暂停」开关）
    pub fn show_context_menu(&self) -> ErgonResult<()> {
        // SAFETY: CreatePopupMenu 创建临时弹出菜单，由 OwnedMenu 在函数返回时自动 DestroyMenu
        let raw_menu = unsafe { CreatePopupMenu() }.map_err(|e| {
            ErgonError::platform("CreatePopupMenu", Some(e.code().0 as u32), e.message())
        })?;
        let Some(menu) = OwnedMenu::new(raw_menu) else {
            return Err(ErgonError::platform(
                "CreatePopupMenu",
                None,
                "弹出菜单句柄无效",
            ));
        };

        let pause_flags = MF_STRING | if self.paused { MF_CHECKED } else { MF_UNCHECKED };
        let pause_text = if self.paused {
            "全局暂停（已暂停：手势与连点已挂起）"
        } else {
            "全局暂停（挂起手势与连点）"
        };
        append_menu_item(&menu, pause_flags, TrayMenuCommand::ToggleGlobalPause, pause_text);
        append_separator(&menu);
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::StartScreenshot,
            &format!("普通截图 ({})", self.capture_hotkey_label),
        );
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::StartQuickScreenshot,
            &format!("快速截图 ({})", self.quick_capture_hotkey_label),
        );
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::PinFromClipboard,
            &format!("剪贴板贴图 ({})", self.pin_hotkey_label),
        );
        if self.click_through_pins > 0 {
            append_menu_item(
                &menu,
                MF_STRING,
                TrayMenuCommand::DisableAllPinClickThrough,
                &format!("解除全部贴图鼠标穿透 ({})", self.click_through_pins),
            );
        }
        if self.active_pins > 0 {
            append_menu_item(
                &menu,
                MF_STRING,
                TrayMenuCommand::CloseAllPins,
                &format!("关闭全部桌面贴图 ({})", self.active_pins),
            );
        }
        append_separator(&menu);
        append_menu_item(&menu, MF_STRING, TrayMenuCommand::OpenSettings, "打开设置...");
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::ExportDiagnostics,
            "导出诊断快照",
        );
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::OpenLogsFolder,
            "打开日志目录 (.logs)",
        );
        append_separator(&menu);
        append_menu_item(&menu, MF_STRING, TrayMenuCommand::ExitApp, "退出 Ergonkit");

        let mut pt = POINT::default();
        // SAFETY: 获取当前鼠标物理坐标用于定位右键菜单
        unsafe {
            let _ = GetCursorPos(&mut pt);
            // 按 Win32 托盘规范先将宿主窗设为前景，保证点击菜单外区域时自动收起
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                menu.raw(),
                TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                Some(0),
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, Default::default(), Default::default());
        }
        Ok(())
    }

    fn build_notify_data(&self) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: self.icon,
            ..Default::default()
        };

        let tip = if self.paused {
            "Ergonkit（全局已暂停）"
        } else {
            "Ergonkit — 轻量效率工具集"
        };
        let encoded: Vec<u16> = tip.encode_utf16().collect();
        let max_len = data.szTip.len().saturating_sub(1);
        let copy_len = encoded.len().min(max_len);
        data.szTip[..copy_len].copy_from_slice(&encoded[..copy_len]);
        data.szTip[copy_len] = 0;
        data
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        if self.added {
            let data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_ICON_UID,
                ..Default::default()
            };
            // SAFETY: 程序退出时同步清理托盘图标，避免系统托盘留下僵尸图标
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
            self.added = false;
        }
    }
}

/// 加载嵌入 PE 资源 #1 的应用图标（带 LR_SHARED 缓存，无需手动 DestroyIcon）；若无则降级系统默认图标
pub fn load_embedded_app_icon() -> HICON {
    // SAFETY: GetModuleHandleW(None) 返回当前 EXE 模块句柄，LoadImageW 以 LR_SHARED 加载只读共享图标资源
    unsafe {
        if let Ok(module) = GetModuleHandleW(None) {
            let hinst = HINSTANCE(module.0);
            // Win32 MAKEINTRESOURCEW(1) 整型资源标识
            let icon_res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
            if let Ok(handle) = LoadImageW(
                Some(hinst),
                icon_res_id,
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            ) {
                if !handle.is_invalid() && !handle.0.is_null() {
                    return HICON(handle.0);
                }
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

fn append_menu_item(
    menu: &OwnedMenu,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    cmd: TrayMenuCommand,
    label: &str,
) {
    let wlabel = to_wide_null(label);
    // SAFETY: menu.raw() 为有效弹出菜单句柄，wlabel 为 NUL 结尾宽字符串
    unsafe {
        let _ = AppendMenuW(menu.raw(), flags, cmd as usize, as_pcwstr(&wlabel));
    }
}

fn append_separator(menu: &OwnedMenu) {
    // SAFETY: menu.raw() 为有效弹出菜单句柄
    unsafe {
        let _ = AppendMenuW(menu.raw(), MF_SEPARATOR, 0, PCWSTR::null());
    }
}
