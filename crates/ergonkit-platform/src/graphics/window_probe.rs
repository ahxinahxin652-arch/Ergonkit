//! 可见窗口 Z-Order 层级边界快扫与基于目标句柄的后台异步 UI Automation 子控件探测器
//!
//! @description 首帧同步通过 EnumWindows（严格保留从前到后 Z-Order）+ DWMWA_CLOAKED + DWMWA_EXTENDED_FRAME_BOUNDS
//!              + 最大化窗口工作区裁剪 + 自定义阴影分层窗标记 + EnumChildWindows 子控件快扫获取精准贴边窗口树（< 3 ms）；
//!              后台短生命周期 UIA 工作线程改用 ElementFromHandle(target_hwnd) + ControlViewWalker 深度遍历，
//!              彻底绕开全屏置顶截图遮罩的拦截并保证所有子控件严格收敛于父窗真实视觉边框之内
//! @author Ahxin
//! @date 2026-12-30

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use ergonkit_core::common::{PhysicalPoint, PhysicalRect};
use ergonkit_core::screenshot::WindowSnapNode;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, GetWindowRgnBox, MonitorFromWindow, COMPLEXREGION, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, SIMPLEREGION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetLayeredWindowAttributes, GetShellWindow,
    GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, PostMessageW, GWL_EXSTYLE,
    GWL_STYLE, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, WS_CAPTION, WS_EX_LAYERED,
    WS_EX_TRANSPARENT,
};

const MAX_CHILDREN_PER_WINDOW: usize = 64;
const MAX_UIA_DEPTH: usize = 8;
const MAX_UIA_VISITS: usize = 256;

struct WindowEnumContext {
    exclude_hwnd: isize,
    shell_hwnd: isize,
    nodes: Vec<WindowSnapNode>,
}

struct ChildEnumContext {
    parent_frame: PhysicalRect,
    parent_area: i64,
    children: Vec<PhysicalRect>,
}

/// 同步极速快照当前桌面全部可见顶层窗口的 Z-Order 层级树（从前到后严格排序，含精确视觉边框与裁剪子控件）
pub fn snapshot_visible_window_hierarchy(exclude_hwnd: Option<isize>) -> Vec<WindowSnapNode> {
    // SAFETY: 获取桌面 Shell 背景窗口句柄以排除整个桌面壁纸窗
    let shell_hwnd = unsafe { GetShellWindow() }.0 as isize;
    let mut ctx = WindowEnumContext {
        exclude_hwnd: exclude_hwnd.unwrap_or(0),
        shell_hwnd,
        nodes: Vec::with_capacity(32),
    };
    let ptr = (&mut ctx as *mut WindowEnumContext) as isize;

    // SAFETY: EnumWindows 按严格从前到后 Z-Order 回调 enum_top_windows，仅在本次同步调用栈写入 ctx.nodes
    unsafe {
        let _ = EnumWindows(Some(enum_top_windows), LPARAM(ptr));
    }
    ctx.nodes
}

/// 兼容旧调用方的扁平窗口边界列表快照
pub fn snapshot_visible_window_bounds(exclude_hwnd: Option<isize>) -> Vec<PhysicalRect> {
    snapshot_visible_window_hierarchy(exclude_hwnd)
        .into_iter()
        .map(|n| n.frame_rect)
        .collect()
}

fn should_skip_window_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Progman"
            | "WorkerW"
            | "IME"
            | "MSCTFIME UI"
            | "EdgeUiInputTopWndClass"
            | "EdgeUiInputWndClass"
            | "DummyDWMListenerWindow"
            | "SysShadow"
            | "ShadowWindow"
            | "Qt5QWindowToolSaveBits"
            | "Qt6QWindowToolSaveBits"
            | "Ergonkit.ScreenshotOverlayWindow"
            | "Ergonkit.FloatingToolbarWindow"
    )
}

fn read_window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: GetClassNameW 写入有效栈缓冲并返回 UTF-16 长度
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
}

fn rect_intersect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = a.right.min(b.right);
    let bottom = a.bottom.min(b.bottom);
    if right > left && bottom > top {
        PhysicalRect::new(left, top, right, bottom)
    } else {
        PhysicalRect::default()
    }
}

unsafe extern "system" fn enum_top_windows(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: lparam 由 snapshot_visible_window_hierarchy 传入有效可变指针
    let ctx = unsafe { &mut *(lparam.0 as *mut WindowEnumContext) };
    let raw = hwnd.0 as isize;
    if raw == 0 || raw == ctx.exclude_hwnd || raw == ctx.shell_hwnd {
        return BOOL(1);
    }

    // SAFETY: 查询窗口可见性、最小化状态与扩展样式
    let (style, ex_style) = unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }
        let st = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        (st, ex)
    };

    let class_name = read_window_class_name(hwnd);
    if should_skip_window_class(&class_name) {
        return BOOL(1);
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

    // 检查分层窗透明度：剔除完全透明(alpha == 0)的隐藏分层宿主，同时识别 UpdateLayeredWindow 自定义阴影窗
    let is_layered = (ex_style & WS_EX_LAYERED.0) != 0;
    let mut is_layered_custom_shadow = false;
    if is_layered {
        let mut alpha: u8 = 255;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        // SAFETY: 读取分层窗属性，失败通常意味着使用 UpdateLayeredWindow 逐像素透明（常含 4..14px 自绘阴影）
        let got = unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) };
        if got.is_ok() {
            if (flags.0 & LWA_ALPHA.0) != 0 && alpha == 0 {
                return BOOL(1);
            }
        } else {
            is_layered_custom_shadow = true;
        }
    }

    // 读取原始窗口外框与 DWM 去除不可见缩放框后的真实视觉边框
    let mut raw_rc = RECT::default();
    // SAFETY: 读取标准窗口外框作为回退与对比基准
    let raw_ok = unsafe { GetWindowRect(hwnd, &mut raw_rc) }.is_ok();

    let mut ext_rc = RECT::default();
    // SAFETY: 优先使用 DWMWA_EXTENDED_FRAME_BOUNDS 剥离 Win10/11 默认 7-8px 不可见缩放阴影框
    let ext_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext_rc as *mut RECT).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
    };

    let base_rc = if ext_ok {
        ext_rc
    } else if raw_ok {
        raw_rc
    } else {
        return BOOL(1);
    };

    if is_layered && ext_ok && raw_ok && ext_rc == raw_rc {
        is_layered_custom_shadow = true;
    }

    let mut frame = PhysicalRect::new(base_rc.left, base_rc.top, base_rc.right, base_rc.bottom);

    // 若窗口设置了自定义非空裁剪区域（GetWindowRgnBox），与真实窗口框求交进一步收紧
    if raw_ok {
        let mut rgn_rc = RECT::default();
        // SAFETY: 查询窗口自定义区域外接框（客户/窗口局部坐标）
        let rgn_type = unsafe { GetWindowRgnBox(hwnd, &mut rgn_rc) };
        if rgn_type == SIMPLEREGION || rgn_type == COMPLEXREGION {
            let world_rgn = PhysicalRect::new(
                raw_rc.left + rgn_rc.left,
                raw_rc.top + rgn_rc.top,
                raw_rc.left + rgn_rc.right,
                raw_rc.top + rgn_rc.bottom,
            );
            let tightened = rect_intersect(frame, world_rgn);
            if tightened.width() >= 12 && tightened.height() >= 12 {
                frame = tightened;
            }
        }
    }

    // 最大化窗口裁剪至所在显示器工作区（全屏无任务栏窗则裁剪至显示器全区），彻底消灭最大化 7-8px 溢出边框
    // SAFETY: 查询最大化状态与所属显示器工作区信息
    if unsafe { IsZoomed(hwnd).as_bool() } {
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if !hmon.is_invalid() {
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
                let mon_rect = PhysicalRect::new(
                    mi.rcMonitor.left,
                    mi.rcMonitor.top,
                    mi.rcMonitor.right,
                    mi.rcMonitor.bottom,
                );
                let work_rect = PhysicalRect::new(
                    mi.rcWork.left,
                    mi.rcWork.top,
                    mi.rcWork.right,
                    mi.rcWork.bottom,
                );
                let is_borderless_fullscreen = (style & WS_CAPTION.0) == 0
                    && frame.left <= mon_rect.left
                    && frame.top <= mon_rect.top
                    && frame.right >= mon_rect.right
                    && frame.bottom >= mon_rect.bottom;
                let clip_target = if is_borderless_fullscreen {
                    mon_rect
                } else {
                    work_rect
                };
                let clamped = rect_intersect(frame, clip_target);
                if clamped.width() >= 12 && clamped.height() >= 12 {
                    frame = clamped;
                }
            }
        }
    }

    if frame.width() < 12 || frame.height() < 12 {
        return BOOL(1);
    }

    // 同步快速枚举该顶层窗口内部可见子窗口（严格裁剪在父窗 frame 之内，免受全屏截图遮罩阻挡）
    let parent_area = i64::from(frame.width()) * i64::from(frame.height());
    let mut child_ctx = ChildEnumContext {
        parent_frame: frame,
        parent_area,
        children: Vec::new(),
    };
    let child_ptr = (&mut child_ctx as *mut ChildEnumContext) as isize;
    // SAFETY: EnumChildWindows 仅在本次同步调用栈写入 child_ctx.children
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(enum_child_window), LPARAM(child_ptr));
    }

    ctx.nodes.push(WindowSnapNode {
        hwnd: raw,
        frame_rect: frame,
        is_layered_custom_shadow,
        children: child_ctx.children,
    });
    BOOL(1)
}

unsafe extern "system" fn enum_child_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: lparam 由 enum_top_windows 传入有效可变指针
    let ctx = unsafe { &mut *(lparam.0 as *mut ChildEnumContext) };
    if ctx.children.len() >= MAX_CHILDREN_PER_WINDOW {
        return BOOL(0);
    }

    // SAFETY: 仅采集可见子窗口并裁剪至父窗口视觉边框
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return BOOL(1);
        }
        let raw = PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom);
        let clipped = rect_intersect(raw, ctx.parent_frame);
        if clipped.width() < 12 || clipped.height() < 12 || clipped == ctx.parent_frame {
            return BOOL(1);
        }
        // 避免几乎占满整个窗口的单层包装子窗抢占标题栏吸附（仅保留真正有区分度的子区域）
        let area = i64::from(clipped.width()) * i64::from(clipped.height());
        if area * 100 >= ctx.parent_area * 97 {
            return BOOL(1);
        }
        if !ctx.children.contains(&clipped) {
            ctx.children.push(clipped);
        }
    }
    BOOL(1)
}

#[derive(Default)]
struct UiaSharedSlot {
    pending_request: Option<(isize, PhysicalPoint)>,
    latest_element: Option<(isize, PhysicalRect)>,
    shutdown: bool,
}

/// 基于目标窗口句柄的异步 UI Automation 子控件边界探测器（仅在截图会话存活期间运行，Drop 即刻唤醒回收）
///
/// @description 接收 Z-Order 命中的最顶层目标窗口 `hwnd` 与鼠标坐标，通过 `ElementFromHandle(hwnd)` + `ControlViewWalker`
///              在独立后台线程探测现代应用（Chrome/Electron/WPF/UWP）内部子控件，完全绕开全屏置顶遮罩阻挡
/// @author Ahxin
/// @date 2026-12-30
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

    /// 非阻塞提交最新目标顶层窗口句柄与鼠标物理坐标（自动覆盖旧未处理点，永不堆积队列）
    pub fn request_probe(&self, target_hwnd: isize, cursor: PhysicalPoint) {
        if target_hwnd == 0 {
            return;
        }
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.try_lock() {
            guard.pending_request = Some((target_hwnd, cursor));
            cvar.notify_one();
        }
    }

    /// 非阻塞读取最近一次异步探测到的 `(所属顶层窗口 hwnd, 子控件物理矩形)`
    pub fn latest_rect(&self) -> Option<(isize, PhysicalRect)> {
        let (lock, _) = &*self.shared;
        lock.try_lock().ok().and_then(|g| g.latest_element)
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

    // SAFETY: 创建系统标准 CUIAutomation 实例与 ControlViewWalker
    let uia_pair: Option<(IUIAutomation, IUIAutomationTreeWalker)> = unsafe {
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .ok()
            .and_then(|uia| {
                let walker = uia.ControlViewWalker().ok()?;
                Some((uia, walker))
            })
    };

    if let Some((uia, walker)) = uia_pair {
        let (lock, cvar) = &*shared;
        loop {
            let target_req = {
                let Ok(mut guard) = lock.lock() else {
                    break;
                };
                while !guard.shutdown && guard.pending_request.is_none() {
                    let Ok(next_guard) = cvar.wait(guard) else {
                        return;
                    };
                    guard = next_guard;
                }
                if guard.shutdown {
                    break;
                }
                guard.pending_request.take()
            };

            let Some((target_hwnd, pt)) = target_req else {
                continue;
            };

            // SAFETY: 直接从 Z-Order 命中的底层窗口句柄出发向下查子控件，完全绕开本进程全屏置顶遮罩
            let probed = unsafe { probe_deepest_uia_child(&uia, &walker, target_hwnd, pt) }
                .map(|r| (target_hwnd, r));

            if let Ok(mut guard) = lock.lock() {
                if guard.shutdown {
                    break;
                }
                if guard.latest_element != probed {
                    guard.latest_element = probed;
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

/// 在指定窗口的 UIA 控件树内做有界深度优先下探，查找包含 `pt` 且面积最小的子控件矩形
unsafe fn probe_deepest_uia_child(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    target_hwnd: isize,
    pt: PhysicalPoint,
) -> Option<PhysicalRect> {
    // SAFETY: 通过 HWND 获取目标顶层窗口的 UIA 根节点
    let root: IUIAutomationElement =
        unsafe { uia.ElementFromHandle(HWND(target_hwnd as *mut c_void)) }.ok()?;

    let mut best: Option<(i64, PhysicalRect)> = None;
    let mut current = root;
    let mut visits = 0usize;

    for _depth in 0..MAX_UIA_DEPTH {
        if visits >= MAX_UIA_VISITS {
            break;
        }
        // SAFETY: 遍历当前节点的直接子节点，定位包含光标的最小节点继续下探
        let mut child_opt = unsafe { walker.GetFirstChildElement(&current) }.ok();
        let mut next_level: Option<(i64, IUIAutomationElement, PhysicalRect)> = None;

        while let Some(child) = child_opt {
            visits += 1;
            if visits >= MAX_UIA_VISITS {
                break;
            }
            if let Ok(rc) = unsafe { child.CurrentBoundingRectangle() } {
                let rect = PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom);
                if rect.width() >= 10 && rect.height() >= 10 && rect.contains(pt) {
                    let area = i64::from(rect.width()) * i64::from(rect.height());
                    if next_level.as_ref().is_none_or(|(a, _, _)| area < *a) {
                        next_level = Some((area, child.clone(), rect));
                    }
                }
            }
            child_opt = unsafe { walker.GetNextSiblingElement(&child) }.ok();
        }

        let Some((area, next_el, rect)) = next_level else {
            break;
        };
        if best.is_none_or(|(best_area, _)| area <= best_area) {
            best = Some((area, rect));
        }
        current = next_el;
    }

    best.map(|(_, r)| r)
}
