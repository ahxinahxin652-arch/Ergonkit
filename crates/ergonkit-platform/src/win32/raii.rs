//! Win32 句柄 RAII 守卫与宽字符转换辅助
//!
//! @description 强制将所有裸 Win32 句柄（HANDLE / HICON / HMENU / HHOOK / COM 单元）包装为 RAII Drop 类型，彻底杜绝资源泄露
//! @author Ahxin
//! @date 2026-12-28

use ergonkit_core::common::{ErgonError, ErgonResult};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DestroyMenu, UnhookWindowsHookEx, HHOOK, HICON, HMENU,
};

/// 托管 Win32 内核句柄（Drop 时自动 CloseHandle）
///
/// @description 用于互斥体、进程令牌、内核事件与计时器句柄的安全生命周期管理
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug)]
pub struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// 接管有效内核句柄；传入无效或空句柄返回 None
    pub fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() || handle.0.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: self.0 由 OwnedHandle 独占所有权且 Drop 仅执行一次
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// 托管 Win32 图标句柄（Drop 时自动 DestroyIcon）
#[derive(Debug)]
pub struct OwnedIcon(HICON);

impl OwnedIcon {
    pub fn new(icon: HICON) -> Option<Self> {
        if icon.is_invalid() || icon.0.is_null() {
            None
        } else {
            Some(Self(icon))
        }
    }

    pub fn raw(&self) -> HICON {
        self.0
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: self.0 为独占创建的 HICON 资源，释放后不再使用
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

/// 托管 Win32 弹出菜单句柄（Drop 时自动 DestroyMenu）
#[derive(Debug)]
pub struct OwnedMenu(HMENU);

impl OwnedMenu {
    pub fn new(menu: HMENU) -> Option<Self> {
        if menu.is_invalid() || menu.0.is_null() {
            None
        } else {
            Some(Self(menu))
        }
    }

    pub fn raw(&self) -> HMENU {
        self.0
    }
}

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: self.0 为 CreatePopupMenu 创建的独占菜单句柄
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
}

/// 托管 Win32 低级钩子句柄（Drop 时自动 UnhookWindowsHookEx）
#[derive(Debug)]
pub struct OwnedHook(HHOOK);

impl OwnedHook {
    pub fn new(hook: HHOOK) -> Option<Self> {
        if hook.is_invalid() || hook.0.is_null() {
            None
        } else {
            Some(Self(hook))
        }
    }

    pub fn raw(&self) -> HHOOK {
        self.0
    }
}

impl Drop for OwnedHook {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: self.0 为本线程安装的独占低级钩子句柄
            unsafe {
                let _ = UnhookWindowsHookEx(self.0);
            }
        }
    }
}

/// STA COM 单元 RAII 守卫（Drop 时自动 CoUninitialize）
pub struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    /// 初始化当前线程为单线程单元（STA），满足 Shell / Direct2D / UIA 需求
    pub fn init_sta() -> ErgonResult<Self> {
        // SAFETY: CoInitializeEx 对当前线程初始化 COM STA，成对由 Drop 调用 CoUninitialize
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else {
            Err(ErgonError::platform(
                "CoInitializeEx",
                Some(hr.0 as u32),
                hr.message(),
            ))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: 与成功返回的 CoInitializeEx 严格一一配对
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// 将 Rust UTF-8 字符串编码为以 NUL 结尾的 UTF-16 宽字符缓冲区
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 获取宽字符切片的 PCWSTR 指针（调用方需保证切片生命周期覆盖 FFI 调用）
pub fn as_pcwstr(wide: &[u16]) -> PCWSTR {
    PCWSTR(wide.as_ptr())
}
