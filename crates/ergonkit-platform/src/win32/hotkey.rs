//! 全局热键注册、差量重绑、录制期临时挂起与 RAII 自动解绑管理器
//!
//! @description 封装 Win32 RegisterHotKey / UnregisterHotKey，支持冲突检测、快捷键录制期间临时挂起防自触发与退出自动释放
//! @author Ahxin
//! @date 2026-12-29

use std::collections::HashMap;

use ergonkit_core::common::{ErgonError, ErgonResult, HotkeySpec};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

/// 业务全局热键标识符
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum HotkeyAction {
    /// 普通截图（默认 F1）
    ScreenshotCapture = 1001,
    /// 剪贴板贴图（默认 F3）
    ScreenshotPin = 1002,
    /// 鼠标连点器启停（默认 F8）
    ClickerToggle = 1003,
    /// 快速截图（选区松手即复制，默认 Shift+F1）
    ScreenshotQuickCapture = 1004,
}

impl HotkeyAction {
    pub const fn as_id(self) -> i32 {
        self as i32
    }

    pub const fn from_id(id: i32) -> Option<Self> {
        match id {
            1001 => Some(Self::ScreenshotCapture),
            1002 => Some(Self::ScreenshotPin),
            1003 => Some(Self::ClickerToggle),
            1004 => Some(Self::ScreenshotQuickCapture),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ScreenshotCapture => "普通截图",
            Self::ScreenshotQuickCapture => "快速截图",
            Self::ScreenshotPin => "桌面贴图",
            Self::ClickerToggle => "连点器启停",
        }
    }

    /// 结构化日志用纯 ASCII 动作标识
    pub const fn log_key(self) -> &'static str {
        match self {
            Self::ScreenshotCapture => "screenshot_capture",
            Self::ScreenshotQuickCapture => "screenshot_quick_capture",
            Self::ScreenshotPin => "screenshot_pin",
            Self::ClickerToggle => "clicker_toggle",
        }
    }
}

/// 全局热键生命周期管理器（Drop 时自动全部 UnregisterHotKey）
///
/// @description 支持差量重绑、快捷键录制期临时挂起防自触发与系统占用冲突探测
/// @author Ahxin
/// @date 2026-12-29
pub struct HotkeyManager {
    hwnd: HWND,
    bound: HashMap<HotkeyAction, HotkeySpec>,
    suspended: bool,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            bound: HashMap::new(),
            suspended: false,
        }
    }

    pub const fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// 注册或差量重绑单个热键（挂起期间仅更新内存期望表，待 resume_all 统一恢复）
    pub fn bind(&mut self, action: HotkeyAction, spec: HotkeySpec) -> ErgonResult<()> {
        if self.bound.get(&action) == Some(&spec) {
            return Ok(());
        }
        if self.suspended {
            self.bound.insert(action, spec);
            return Ok(());
        }

        let prev = self.bound.get(&action).copied();
        self.unbind(action);

        if let Err(err) = self.register_raw(action, spec) {
            // 新热键被外部程序占用时，自动尝试回滚旧绑定防止热键意外失效
            if let Some(old) = prev {
                if self.register_raw(action, old).is_ok() {
                    self.bound.insert(action, old);
                }
            }
            return Err(err);
        }

        self.bound.insert(action, spec);
        Ok(())
    }

    /// 在热键挂起期间探测某候选热键是否已被外部程序占用（不会破坏已有内存绑定表）
    pub fn probe_os_available(&self, action: HotkeyAction, spec: HotkeySpec) -> ErgonResult<()> {
        if !self.suspended && self.bound.get(&action) == Some(&spec) {
            return Ok(());
        }
        self.register_raw(action, spec)?;
        // SAFETY: 与上方刚刚成功的 RegisterHotKey 严格配对释放探测槽位
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), action.as_id());
        }
        Ok(())
    }

    /// 临时挂起全部系统全局热键（供设置页快捷键录制期间防自触发）
    pub fn suspend_all(&mut self) {
        if self.suspended {
            return;
        }
        self.suspended = true;
        for action in self.bound.keys().copied() {
            // SAFETY: 仅解绑已成功注册的系统热键句柄，保留内存表待恢复
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), action.as_id());
            }
        }
    }

    /// 恢复此前挂起的全部全局热键，返回可能发生的系统冲突列表
    pub fn resume_all(&mut self) -> Vec<(HotkeyAction, ErgonError)> {
        if !self.suspended {
            return Vec::new();
        }
        self.suspended = false;
        let entries: Vec<(HotkeyAction, HotkeySpec)> =
            self.bound.iter().map(|(&a, &s)| (a, s)).collect();
        let mut errors = Vec::new();
        for (action, spec) in entries {
            if let Err(err) = self.register_raw(action, spec) {
                self.bound.remove(&action);
                errors.push((action, err));
            }
        }
        errors
    }

    /// 解除指定动作的热键绑定
    pub fn unbind(&mut self, action: HotkeyAction) {
        if self.bound.remove(&action).is_some() && !self.suspended {
            // SAFETY: 与成功的 RegisterHotKey 严格配对
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), action.as_id());
            }
        }
    }

    /// 解除全部已绑定热键
    pub fn unbind_all(&mut self) {
        let actions: Vec<HotkeyAction> = self.bound.keys().copied().collect();
        for action in actions {
            self.unbind(action);
        }
    }

    fn register_raw(&self, action: HotkeyAction, spec: HotkeySpec) -> ErgonResult<()> {
        let mut mods = MOD_NOREPEAT;
        if spec.alt {
            mods |= MOD_ALT;
        }
        if spec.ctrl {
            mods |= MOD_CONTROL;
        }
        if spec.shift {
            mods |= MOD_SHIFT;
        }
        if spec.win {
            mods |= MOD_WIN;
        }

        // SAFETY: self.hwnd 为宿主消息窗口有效句柄，mods 与 vk 为合法 Win32 热键参数
        let res = unsafe {
            RegisterHotKey(
                Some(self.hwnd),
                action.as_id(),
                HOT_KEY_MODIFIERS(mods.0),
                spec.vk,
            )
        };
        if res.is_err() {
            return Err(ErgonError::HotkeyConflict {
                action: action.label().to_string(),
                shortcut: spec.display_label(),
            });
        }
        Ok(())
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unbind_all();
    }
}
