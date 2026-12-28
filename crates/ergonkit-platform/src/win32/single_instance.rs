//! 单实例进程互斥与既有实例唤醒
//!
//! @description 基于命名内核互斥体 Local\Ergonkit.SingleInstance 保证单进程常驻；二次启动时广播自定义窗口消息唤醒既有实例后退出
//! @author Ahxin
//! @date 2026-12-28

use ergonkit_core::common::{ErgonError, ErgonResult};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, RegisterWindowMessageW, HWND_BROADCAST,
};

use super::raii::{as_pcwstr, to_wide_null, OwnedHandle};

const MUTEX_NAME: &str = r"Local\Ergonkit.SingleInstance";
const ACTIVATE_MSG_NAME: &str = "Ergonkit.ActivateExistingInstance";

/// 获取跨进程约定的既有实例唤醒消息 ID
pub fn activate_window_message_id() -> u32 {
    let wname = to_wide_null(ACTIVATE_MSG_NAME);
    // SAFETY: RegisterWindowMessageW 仅读取有效 NUL 结尾宽字符串，返回全局唯一消息 ID
    unsafe { RegisterWindowMessageW(as_pcwstr(&wname)) }
}

/// 单实例内核互斥体 RAII 守卫
///
/// @description 持有命名 Mutex 直到程序优雅退出自动释放
/// @author Ahxin
/// @date 2026-12-28
pub struct SingleInstanceGuard {
    _mutex: OwnedHandle,
}

impl SingleInstanceGuard {
    /// 尝试抢占全局单实例互斥体；若已有实例运行则广播唤醒消息并返回 AlreadyRunning
    pub fn acquire_or_notify_existing() -> ErgonResult<Self> {
        let wname = to_wide_null(MUTEX_NAME);
        // SAFETY: CreateMutexW 创建命名本地会话互斥体，返回句柄立即交由 OwnedHandle 托管
        let raw = unsafe { CreateMutexW(None, false, as_pcwstr(&wname)) }.map_err(|e| {
            ErgonError::platform("CreateMutexW", Some(e.code().0 as u32), e.message())
        })?;

        // SAFETY: 紧邻 CreateMutexW 调用 GetLastError 读取当前线程错误码判定互斥体是否已存在
        let last_err = unsafe { GetLastError() };
        let Some(owned) = OwnedHandle::new(raw) else {
            return Err(ErgonError::platform(
                "CreateMutexW",
                None,
                "返回了无效互斥体句柄",
            ));
        };

        if last_err == ERROR_ALREADY_EXISTS {
            let msg = activate_window_message_id();
            if msg != 0 {
                // SAFETY: 向当前桌面顶层窗广播轻量激活消息（无指针负载）
                unsafe {
                    let _ = PostMessageW(Some(HWND_BROADCAST), msg, WPARAM(0), LPARAM(0));
                }
            }
            return Err(ErgonError::AlreadyRunning);
        }

        Ok(Self { _mutex: owned })
    }
}
