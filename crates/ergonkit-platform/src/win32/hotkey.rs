//! 全局热键注册、差量重绑与 RAII 自动解绑管理器
//!
//! @description 封装 Win32 RegisterHotKey / UnregisterHotKey，支持冲突检测与业务标识映射，退出时自动释放所有热键
//! @author Ahxin
//! @date 2026-12-28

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
    /// 极速截图（默认 F1）
    ScreenshotCapture = 1001,
    /// 剪贴板贴图（默认 F3）
    ScreenshotPin = 1002,
    /// 鼠标连点器启停（默认 F8）
    ClickerToggle = 1003,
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
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ScreenshotCapture => "极速截图",
            Self::ScreenshotPin => "桌面贴图",
            Self::ClickerToggle => "连点器启停",
        }
    }

    /// 结构化日志用纯 ASCII 动作标识
    pub const fn log_key(self) -> &'static str {
        match self {
            Self::ScreenshotCapture => "screenshot_capture",
            Self::ScreenshotPin => "screenshot_pin",
            Self::ClickerToggle => "clicker_toggle",
        }
    }
}

/// 全局热键生命周期管理器（Drop 时自动全部 UnregisterHotKey）
///
/// @description 支持差量重绑：快捷键未变化时跳过重复注册，冲突时返回结构化 HotkeyConflict 错误
/// @author Ahxin
/// @date 2026-12-28
pub struct HotkeyManager {
    hwnd: HWND,
    bound: HashMap<HotkeyAction, HotkeySpec>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            bound: HashMap::new(),
        }
    }

    /// 注册或差量重绑单个热键
    pub fn bind(&mut self, action: HotkeyAction, spec: HotkeySpec) -> ErgonResult<()> {
        if self.bound.get(&action) == Some(&spec) {
            return Ok(());
        }
        self.unbind(action);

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

        self.bound.insert(action, spec);
        Ok(())
    }

    /// 解除指定动作的热键绑定
    pub fn unbind(&mut self, action: HotkeyAction) {
        if self.bound.remove(&action).is_some() {
            // SAFETY: 与上方成功的 RegisterHotKey 严格配对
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
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unbind_all();
    }
}
