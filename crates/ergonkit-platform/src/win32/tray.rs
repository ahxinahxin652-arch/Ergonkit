//! 系统托盘常驻图标与顶层「全局暂停」快捷菜单
//!
//! @description 封装 Shell_NotifyIconW 托盘驻留、TaskbarCreated 自动重建，以及复用共享单语言 LocaleCatalog 的原生右键菜单；
//!              开启「全局暂停」时自动灰显禁用托盘内的截图与贴图快捷入口
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::mem::{forget, size_of};
use std::rc::Rc;

use ergonkit_core::common::{ErgonError, ErgonResult, LocaleCatalog, TextKey};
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
    LR_SHARED, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

use super::raii::{as_pcwstr, to_wide_null, OwnedMenu};

/// 托盘回调自定义窗口消息 ID
pub const WM_TRAY_CALLBACK: u32 = WM_APP + 10;

/// 托盘图标固定标识
const TRAY_ICON_UID: u32 = 1;

/// 托盘二级菜单分组项轻量快照
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayGroupEntry {
    pub name: String,
    pub is_default: bool,
    pub item_count: usize,
    pub is_active: bool,
}

const CMD_TRAY_SELECT_GROUP_BASE: usize = 2100;
const CMD_TRAY_SELECT_GROUP_MAX: usize = 2131;

/// 托盘菜单命令枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuCommand {
    /// 顶层一键「全局暂停（挂起全局热键、截图贴图及全部效率功能）」
    ToggleGlobalPause,
    /// 打开原生设置窗口
    OpenSettings,
    /// 一键导出三维度诊断快照
    ExportDiagnostics,
    /// 打开日志目录
    OpenLogsFolder,
    /// 安全退出 Ergonkit
    ExitApp,
    /// 立即发起普通截图
    StartScreenshot,
    /// 从剪贴板或当前分组画册贴图/翻页
    PinFromClipboard,
    /// 恢复全部已关闭（隐藏暂存）的桌面贴图
    RestoreClosedPins,
    /// 一键销毁全部桌面贴图（含已关闭暂存）
    DestroyAllPins,
    /// 立即发起快速截图（选区松手即复制）
    StartQuickScreenshot,
    /// 打开当前非默认分组持久化目录
    OpenActiveGroupFolder,
    /// 清空当前非默认分组全部持久化图片
    ClearActiveGroup,
    /// 切换激活贴图分组（按托盘菜单分组列表下标索引）
    SelectGroup(usize),
}

impl TrayMenuCommand {
    pub const fn to_raw(self) -> usize {
        match self {
            Self::ToggleGlobalPause => 2001,
            Self::OpenSettings => 2002,
            Self::ExportDiagnostics => 2003,
            Self::OpenLogsFolder => 2004,
            Self::ExitApp => 2005,
            Self::StartScreenshot => 2010,
            Self::PinFromClipboard => 2011,
            Self::RestoreClosedPins => 2012,
            Self::DestroyAllPins => 2013,
            Self::StartQuickScreenshot => 2014,
            Self::OpenActiveGroupFolder => 2015,
            Self::ClearActiveGroup => 2016,
            Self::SelectGroup(idx) => CMD_TRAY_SELECT_GROUP_BASE + idx,
        }
    }

    pub const fn from_raw(id: usize) -> Option<Self> {
        match id {
            2001 => Some(Self::ToggleGlobalPause),
            2002 => Some(Self::OpenSettings),
            2003 => Some(Self::ExportDiagnostics),
            2004 => Some(Self::OpenLogsFolder),
            2005 => Some(Self::ExitApp),
            2010 => Some(Self::StartScreenshot),
            2011 => Some(Self::PinFromClipboard),
            2012 => Some(Self::RestoreClosedPins),
            2013 => Some(Self::DestroyAllPins),
            2014 => Some(Self::StartQuickScreenshot),
            2015 => Some(Self::OpenActiveGroupFolder),
            2016 => Some(Self::ClearActiveGroup),
            CMD_TRAY_SELECT_GROUP_BASE..=CMD_TRAY_SELECT_GROUP_MAX => {
                Some(Self::SelectGroup(id - CMD_TRAY_SELECT_GROUP_BASE))
            }
            _ => None,
        }
    }
}

/// 系统托盘宿主（Drop 时自动执行 NIM_DELETE 清理残影图标）
///
/// @description 共享应用唯一的按需单语言 LocaleCatalog，实时同步全局暂停状态、活跃分组与多语言托盘提示
/// @author Ahxin
/// @date 2026-12-29
pub struct TrayHost {
    hwnd: HWND,
    icon: HICON,
    added: bool,
    paused: bool,
    active_pins: usize,
    closed_pins: usize,
    capture_hotkey_label: String,
    quick_capture_hotkey_label: String,
    pin_hotkey_label: String,
    groups: Vec<TrayGroupEntry>,
    locale: Rc<RefCell<LocaleCatalog>>,
}

impl TrayHost {
    /// 在系统托盘创建 Ergonkit 图标
    pub fn create(
        hwnd: HWND,
        initial_paused: bool,
        locale: Rc<RefCell<LocaleCatalog>>,
    ) -> ErgonResult<Self> {
        let icon = load_embedded_app_icon();
        let mut host = Self {
            hwnd,
            icon,
            added: false,
            paused: initial_paused,
            active_pins: 0,
            closed_pins: 0,
            capture_hotkey_label: String::from("F1"),
            quick_capture_hotkey_label: String::from("Shift+F1"),
            pin_hotkey_label: String::from("F3"),
            groups: Vec::new(),
            locale,
        };
        host.add_to_tray()?;
        Ok(host)
    }

    /// 同步活跃贴图数与已关闭（可恢复）贴图数
    pub fn set_pin_counts(&mut self, active_pins: usize, closed_pins: usize) {
        self.active_pins = active_pins;
        self.closed_pins = closed_pins;
    }

    /// 同步托盘分组列表并即时刷新悬停提示中的当前分组与图片计数
    pub fn set_groups(&mut self, groups: Vec<TrayGroupEntry>) {
        if self.groups != groups {
            self.groups = groups;
            self.refresh_tooltip();
        }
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
        self.refresh_tooltip();
    }

    /// 刷新托盘悬停提示（语言热切换或暂停态变更时调用）
    pub fn refresh_tooltip(&self) {
        if self.added {
            let data = self.build_notify_data();
            // SAFETY: 更新已添加的托盘图标悬停提示
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
            }
        }
    }

    /// 弹出托盘右键菜单（全局暂停开启时自动灰显禁用截图与贴图触发项）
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

        let loc = self.locale.borrow();
        let pause_flags = MF_STRING | if self.paused { MF_CHECKED } else { MF_UNCHECKED };
        let pause_text = if self.paused {
            loc.get(TextKey::TrayGlobalPauseActive)
        } else {
            loc.get(TextKey::TrayGlobalPause)
        };
        append_menu_item(&menu, pause_flags, TrayMenuCommand::ToggleGlobalPause, pause_text);
        append_separator(&menu);

        let action_flags = if self.paused {
            MF_STRING | MF_GRAYED
        } else {
            MF_STRING
        };
        append_menu_item(
            &menu,
            action_flags,
            TrayMenuCommand::StartScreenshot,
            &loc.fmt1(TextKey::TrayScreenshot, &self.capture_hotkey_label),
        );
        append_menu_item(
            &menu,
            action_flags,
            TrayMenuCommand::StartQuickScreenshot,
            &loc.fmt1(
                TextKey::TrayQuickScreenshot,
                &self.quick_capture_hotkey_label,
            ),
        );
        let active_group = self.groups.iter().find(|g| g.is_active);
        let pin_label_key = if active_group.is_some_and(|g| !g.is_default) {
            TextKey::TrayPinGallery
        } else {
            TextKey::TrayPinClipboard
        };
        append_menu_item(
            &menu,
            action_flags,
            TrayMenuCommand::PinFromClipboard,
            &loc.fmt1(pin_label_key, &self.pin_hotkey_label),
        );

        // 分组二级子菜单：一眼查看全部组及图片数量、快捷切换/打开目录/清空
        if !self.groups.is_empty() {
            if let Ok(raw_sub) = unsafe { CreatePopupMenu() } {
                if let Some(sub) = OwnedMenu::new(raw_sub) {
                    let mut inserted_sep = false;
                    for (idx, g) in self.groups.iter().take(32).enumerate() {
                        if !g.is_default && !inserted_sep && idx > 0 {
                            append_separator(&sub);
                            inserted_sep = true;
                        }
                        let flag = MF_STRING | if g.is_active { MF_CHECKED } else { MF_UNCHECKED };
                        let label = if g.is_default {
                            loc.fmt1(TextKey::TrayGroupDefaultItem, &g.name)
                        } else {
                            format!("{} ({})", g.name, g.item_count)
                        };
                        append_menu_item(&sub, flag, TrayMenuCommand::SelectGroup(idx), &label);
                    }
                    if let Some(cur) = active_group.filter(|g| !g.is_default) {
                        append_separator(&sub);
                        append_menu_item(
                            &sub,
                            MF_STRING,
                            TrayMenuCommand::OpenActiveGroupFolder,
                            loc.get(TextKey::TrayGroupOpenDir),
                        );
                        let clear_flag = if cur.item_count > 0 {
                            MF_STRING
                        } else {
                            MF_STRING | MF_GRAYED
                        };
                        append_menu_item(
                            &sub,
                            clear_flag,
                            TrayMenuCommand::ClearActiveGroup,
                            &loc.fmt1(TextKey::TrayGroupClear, &cur.item_count.to_string()),
                        );
                    }
                    let summary = match active_group {
                        Some(cur) if !cur.is_default => {
                            format!("{} ({})", cur.name, cur.item_count)
                        }
                        Some(cur) => cur.name.clone(),
                        None => loc.get(TextKey::GroupDefaultName).to_string(),
                    };
                    let title = loc.fmt1(TextKey::TrayGroupMenu, &summary);
                    append_submenu_item(&menu, sub, &title);
                }
            }
        }
        if self.closed_pins > 0 {
            append_menu_item(
                &menu,
                MF_STRING,
                TrayMenuCommand::RestoreClosedPins,
                &loc.fmt1(TextKey::TrayRestorePins, &self.closed_pins.to_string()),
            );
        }
        if self.active_pins > 0 || self.closed_pins > 0 {
            let total = self.active_pins + self.closed_pins;
            append_menu_item(
                &menu,
                MF_STRING,
                TrayMenuCommand::DestroyAllPins,
                &loc.fmt1(TextKey::TrayDestroyAllPins, &total.to_string()),
            );
        }
        append_separator(&menu);
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::OpenSettings,
            loc.get(TextKey::TrayOpenSettings),
        );
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::ExportDiagnostics,
            loc.get(TextKey::TrayExportDiagnostics),
        );
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::OpenLogsFolder,
            loc.get(TextKey::TrayOpenLogs),
        );
        append_separator(&menu);
        append_menu_item(
            &menu,
            MF_STRING,
            TrayMenuCommand::ExitApp,
            loc.get(TextKey::TrayExit),
        );
        drop(loc);

        let mut pt = POINT::default();
        // SAFETY: 获取当前鼠标物理坐标用于定位右键菜单
        unsafe {
            let _ = GetCursorPos(&mut pt);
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

        let loc = self.locale.borrow();
        let tip = if self.paused {
            loc.get(TextKey::TrayTipPaused).to_string()
        } else if let Some(cur) = self.groups.iter().find(|g| g.is_active && !g.is_default) {
            format!("Ergonkit · {} ({})", cur.name, cur.item_count)
        } else {
            loc.get(TextKey::TrayTipRunning).to_string()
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
        let _ = AppendMenuW(menu.raw(), flags, cmd.to_raw(), as_pcwstr(&wlabel));
    }
}

fn append_submenu_item(parent: &OwnedMenu, child: OwnedMenu, label: &str) {
    let wlabel = to_wide_null(label);
    let child_raw = child.raw();
    // SAFETY: AppendMenuW(MF_POPUP) 成功时子菜单所有权移交给父菜单，需 forget(child) 避免双重 DestroyMenu
    let ok = unsafe {
        AppendMenuW(
            parent.raw(),
            MF_POPUP | MF_STRING,
            child_raw.0 as usize,
            as_pcwstr(&wlabel),
        )
        .is_ok()
    };
    if ok {
        forget(child);
    }
}

fn append_separator(menu: &OwnedMenu) {
    // SAFETY: menu.raw() 为有效弹出菜单句柄
    unsafe {
        let _ = AppendMenuW(menu.raw(), MF_SEPARATOR, 0, PCWSTR::null());
    }
}
