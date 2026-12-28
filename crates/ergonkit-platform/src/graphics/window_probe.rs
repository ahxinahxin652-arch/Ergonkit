//! 可见窗口边界极速快扫与后台异步 UI Automation 子控件探测器
//!
//! @description 首帧同步通过 EnumWindows + DWMWA_CLOAKED + DWMWA_EXTENDED_FRAME_BOUNDS 获取零阴影真实窗口边界（< 2 ms），
//!              并在截图会话期间按需启用独立短生命周期 UIA 工作线程异步探测光标下子控件矩形，绝不卡顿首帧或鼠标移动
//! @author Ahxin
//! @date 2026-12-28

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use ergonkit_core::common::{PhysicalPoint, PhysicalRect};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetShellWindow, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible,
    PostMessageW, GWL_EXSTYLE, WS_EX_TRANSPARENT,
};

struct WindowEnumContext {
    exclude_hwnd: isize,
    shell_hwnd: isize,
    rects: Vec<PhysicalRect>,
}

/// 同步极速快照当前桌面所有可见顶层窗口的真实物理边框（自动剔除透明阴影、最小化窗与隐藏 UWP 窗）
pub fn snapshot_visible_window_bounds(exclude_hwnd: Option<isize>) -> Vec<PhysicalRect> {
    // SAFETY: 获取桌面 Shell 背景窗口句柄以排除整个桌面壁纸窗
    let shell_hwnd = unsafe { GetShellWindow() }.0 as isize;
    let mut ctx = WindowEnumContext {
        exclude_hwnd: exclude_hwnd.unwrap_or(0),
        shell_hwnd,
        rects: Vec::with_capacity(32),
    };
    let ptr = (&mut ctx as *mut WindowEnumContext) as isize;

    // SAFETY: enum_top_windows 仅在同步 EnumWindows 调用栈内写入 ctx.rects
    unsafe {
        let _ = EnumWindows(Some(enum_top_windows), LPARAM(ptr));
    }
    ctx.rects
}

unsafe extern "system" fn enum_top_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: lparam 由 snapshot_visible_window_bounds 传入有效可变指针
    let ctx = unsafe { &mut *(lparam.0 as *mut WindowEnumContext) };
    let raw = hwnd.0 as isize;
    if raw == 0 || raw == ctx.exclude_hwnd || raw == ctx.shell_hwnd {
        return BOOL(1);
    }

    // SAFETY: 查询窗口可见性与最小化状态
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        // 跳过全鼠标穿透浮层窗
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }
    }

    // 过滤 Windows 10/11 后台挂起的 Cloaked UWP / 虚拟桌面隐藏窗口
    let mut cloaked: u32 = 0;
    // SAFETY: DWMWA_CLOAKED 读取 u32 标志位
    let cloak_res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if cloak_res.is_ok() && cloaked != 0 {
        return BOOL(1);
    }

    // 优先使用 DWMWA_EXTENDED_FRAME_BOUNDS 获取去除窗口外围阴影后的真实视觉边框
    let mut rc = RECT::default();
    // SAFETY: 读取真实视觉边框 RECT，失败时降级 GetWindowRect
    let ext_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rc as *mut RECT).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if !ext_ok {
        // SAFETY: 回退标准窗口外框
        if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
            return BOOL(1);
        }
    }

    let rect = PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom);
    if rect.width() >= 12 && rect.height() >= 12 {
        ctx.rects.push(rect);
    }
    BOOL(1)
}

#[derive(Default)]
struct UiaSharedSlot {
    pending_point: Option<PhysicalPoint>,
    latest_element_rect: Option<PhysicalRect>,
    shutdown: bool,
}

/// 异步 UI Automation 子控件边界探测器（仅在截图会话存活期间运行，Drop 即刻唤醒并回收线程）
///
/// @description 自动合并高频鼠标移动请求，后台非阻塞查询光标下 UIA 控件矩形并通过窗口消息通知遮罩刷新
/// @author Ahxin
/// @date 2026-12-28
pub struct AsyncUiaProber {
    shared: Arc<(Mutex<UiaSharedSlot>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl AsyncUiaProber {
    /// 启动绑定到指定截图遮罩窗口的异步 UIA 探测线程
    pub fn start(notify_hwnd_raw: isize, notify_msg: u32) -> Self {
        let shared = Arc::new((Mutex::new(UiaSharedSlot::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);

        let worker = thread::Builder::new()
            .name(String::from("ergonkit-uia-probe"))
            .spawn(move || {
                run_uia_worker(worker_shared, notify_hwnd_raw, notify_msg);
            })
            .ok();

        Self { shared, worker }
    }

    /// 非阻塞提交最新鼠标物理坐标（覆盖旧未处理点，永不堆积队列）
    pub fn request_probe(&self, cursor: PhysicalPoint) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.try_lock() {
            guard.pending_point = Some(cursor);
            cvar.notify_one();
        }
    }

    /// 非阻塞读取最近一次异步探测到的子控件物理矩形
    pub fn latest_rect(&self) -> Option<PhysicalRect> {
        let (lock, _) = &*self.shared;
        lock.try_lock().ok().and_then(|g| g.latest_element_rect)
    }
}

impl Drop for AsyncUiaProber {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            cvar.notify_all();
        }
        // 不阻塞主 UI 消息泵死等跨进程慢 UIA 响应：线程收到 shutdown 后即刻自行退出回收
        let _ = self.worker.take();
    }
}

fn run_uia_worker(
    shared: Arc<(Mutex<UiaSharedSlot>, Condvar)>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
) {
    // SAFETY: 在独立后台工作线程初始化 MTA COM 单元，退出时严格配对 CoUninitialize
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let com_ok = hr.is_ok();

    // SAFETY: 创建系统标准 CUIAutomation 实例
    let uia_opt: Option<IUIAutomation> =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };

    if let Some(uia) = uia_opt {
        let (lock, cvar) = &*shared;
        loop {
            let target_pt = {
                let Ok(mut guard) = lock.lock() else {
                    break;
                };
                while !guard.shutdown && guard.pending_point.is_none() {
                    let Ok(next_guard) = cvar.wait(guard) else {
                        return;
                    };
                    guard = next_guard;
                }
                if guard.shutdown {
                    break;
                }
                guard.pending_point.take()
            };

            let Some(pt) = target_pt else {
                continue;
            };

            // SAFETY: 调用 UIA 查询屏幕坐标下的控件包围盒（可能跨进程访问，已在后台线程完全隔离）
            let probed = unsafe {
                uia.ElementFromPoint(POINT { x: pt.x, y: pt.y })
                    .ok()
                    .and_then(|el| el.CurrentBoundingRectangle().ok())
                    .map(|rc| PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom))
                    .filter(|r| r.width() >= 8 && r.height() >= 8)
            };

            if let Ok(mut guard) = lock.lock() {
                if guard.shutdown {
                    break;
                }
                if guard.latest_element_rect != probed {
                    guard.latest_element_rect = probed;
                    let hwnd = HWND(notify_hwnd_raw as *mut c_void);
                    // SAFETY: 异步投递轻量通知消息唤醒遮罩重绘候选框
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), notify_msg, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
    }

    if com_ok {
        // SAFETY: 与线程入口 CoInitializeEx 配对卸载
        unsafe {
            CoUninitialize();
        }
    }
}
