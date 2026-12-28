//! 低级钩子安全协议与崩溃应急解钩槽
//!
//! @description 定义全程序统一的 SendInput 防递归注入魔数 ERGONKIT_INJECTED_TAG，并维护全局无锁原子钩子槽位供 Panic Hook 第一时间卸载全局鼠标/键盘钩子
//! @author Ahxin
//! @date 2026-12-28

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::UI::WindowsAndMessaging::{UnhookWindowsHookEx, HHOOK};

/// 本程序所有自发 SendInput 必须携带的统一防递归魔数（dwExtraInfo）
pub const ERGONKIT_INJECTED_TAG: usize = 0x4552_474B_5441_4701;

static MOUSE_HOOK_SLOT: AtomicIsize = AtomicIsize::new(0);
static KEYBOARD_HOOK_SLOT: AtomicIsize = AtomicIsize::new(0);

/// 登记当前活跃的低级鼠标钩子句柄（供 Panic 应急卸载使用）
pub fn register_emergency_mouse_hook(raw_hhook: isize) {
    MOUSE_HOOK_SLOT.store(raw_hhook, Ordering::SeqCst);
}

/// 登记当前活跃的低级键盘钩子句柄（供 Panic 应急卸载使用）
pub fn register_emergency_keyboard_hook(raw_hhook: isize) {
    KEYBOARD_HOOK_SLOT.store(raw_hhook, Ordering::SeqCst);
}

/// 清除已正常卸载的鼠标钩子登记
pub fn clear_emergency_mouse_hook() {
    MOUSE_HOOK_SLOT.store(0, Ordering::SeqCst);
}

/// 清除已正常卸载的键盘钩子登记
pub fn clear_emergency_keyboard_hook() {
    KEYBOARD_HOOK_SLOT.store(0, Ordering::SeqCst);
}

/// 无锁应急解钩：在 Panic Hook 或紧急退出时第一时间卸载所有全局低级钩子，彻底防止鼠标/键盘假死
pub fn emergency_unhook_all() {
    let mouse_raw = MOUSE_HOOK_SLOT.swap(0, Ordering::SeqCst);
    if mouse_raw != 0 {
        let hook = HHOOK(mouse_raw as *mut c_void);
        // SAFETY: mouse_raw 由本进程 SetWindowsHookExW 登记且通过原子 swap 确保至多卸载一次
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }

    let kb_raw = KEYBOARD_HOOK_SLOT.swap(0, Ordering::SeqCst);
    if kb_raw != 0 {
        let hook = HHOOK(kb_raw as *mut c_void);
        // SAFETY: kb_raw 由本进程 SetWindowsHookExW 登记且通过原子 swap 确保至多卸载一次
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
}
