//! 可见窗口 Z-Order 层级边界快扫与前景绘制序异步 UI Automation 子控件探测器
//!
//! @description 首帧同步通过 EnumWindows（严格保留从前到后 Z-Order）+ DWMWA_CLOAKED + DWMWA_EXTENDED_FRAME_BOUNDS
//!              + Win11 DWMWA_VISIBLE_FRAME_BORDER_THICKNESS 1px 外框剥离 + 最大化工作区裁剪 + EnumChildWindows 采集精准窗口树；
//!              后台短生命周期 UIA 工作线程改用 ElementFromHandle(target_hwnd) + 逆序（Last→Previous 前景绘制序）有界 DFS，
//!              过滤离屏节点、跳过空透明遮罩并优先命中前景模态弹窗，返回由深到浅候选链交由冻结底图视觉边界校验器筛选
//! @author Ahxin
//! @date 2026-12-30

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use ergonkit_core::common::{PhysicalPoint, PhysicalRect};
use ergonkit_core::screenshot::WindowSnapNode;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, GetWindowRgnBox, MonitorFromWindow, COMPLEXREGION,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, SIMPLEREGION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
    UIA_CustomControlTypeId, UIA_DocumentControlTypeId, UIA_GroupControlTypeId,
    UIA_PaneControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetClientRect, GetCursorPos,
    GetLayeredWindowAttributes, GetShellWindow, GetWindowLongW, GetWindowRect, IsIconic,
    IsWindowVisible, IsZoomed, PostMessageW, GWL_EXSTYLE, GWL_STYLE,
    LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, WS_CAPTION, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

const MAX_CHILDREN_PER_WINDOW: usize = 64;
const MAX_UIA_DEPTH: usize = 10;
const MAX_UIA_VISITS: usize = 320;
const MAX_UIA_CHAIN: usize = 8;

/// 读取当前系统鼠标指针的物理屏幕坐标（用于截图遮罩首帧即刻吸附光标下窗口）
pub fn current_cursor_position() -> Option<PhysicalPoint> {
    let mut pt = POINT::default();
    // SAFETY: GetCursorPos 写入有效栈结构体
    unsafe { GetCursorPos(&mut pt) }
        .ok()
        .map(|()| PhysicalPoint::new(pt.x, pt.y))
}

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

/// 同步极速快照当前桌面全部可见顶层窗口的 Z-Order 层级树（从前到后严格排序，含精确剥边后的视觉边框与裁剪子控件）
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
        // SAFETY: 读取分层窗属性，失败通常意味着使用 UpdateLayeredWindow 逐像素透明（常含 4..16px 自绘阴影）
        let got = unsafe {
            GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags))
        };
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

    // SAFETY: 查询最大化状态
    let is_maximized = unsafe { IsZoomed(hwnd).as_bool() };
    if is_maximized {
        // 最大化窗口裁剪至所在显示器工作区（全屏无任务栏窗则裁剪至显示器全区），彻底消灭最大化 7-8px 溢出边框
        // SAFETY: 获取所属显示器工作区信息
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
    } else if ext_ok && !is_layered_custom_shadow {
        // 非最大化普通窗：剥离 Win11 DWMWA_VISIBLE_FRAME_BORDER_THICKNESS（通常 1px，高 DPI 1-2px）外围轮廓线，
        // 一步到位贴合实体窗体（消除「先 182x462 再跳 180x460」与外沿 1px 背景/彩边透出）
        let mut visible_border: u32 = 0;
        // SAFETY: 查询 Win11 可见外框厚度（Win10 返回失败自动走下方自定义标题栏客户区对照）
        let got_border = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
                (&mut visible_border as *mut u32).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
            .is_ok()
        };
        if got_border && (1..=3).contains(&visible_border) {
            let b = visible_border as i32;
            let inset = PhysicalRect::new(
                frame.left + b,
                frame.top + b,
                frame.right - b,
                frame.bottom - b,
            );
            if inset.width() >= 24 && inset.height() >= 24 {
                frame = inset;
            }
        } else {
            // Win10 / 自定义标题栏回退：若客户区在四边均仅内缩 1..=2px，直接收紧至客户区消除外沿 1px 细边
            let mut client_rc = RECT::default();
            let mut origin = POINT::default();
            // SAFETY: 读取客户区矩形并映射至屏幕坐标
            let client_ok = unsafe {
                GetClientRect(hwnd, &mut client_rc).is_ok()
                    && ClientToScreen(hwnd, &mut origin).as_bool()
            };
            if client_ok && client_rc.right > 24 && client_rc.bottom > 24 {
                let c_rect = PhysicalRect::new(
                    origin.x,
                    origin.y,
                    origin.x + client_rc.right,
                    origin.y + client_rc.bottom,
                );
                let dl = c_rect.left - frame.left;
                let dt = c_rect.top - frame.top;
                let dr = frame.right - c_rect.right;
                let db = frame.bottom - c_rect.bottom;
                if (0..=2).contains(&dl)
                    && (0..=2).contains(&dt)
                    && (0..=2).contains(&dr)
                    && (0..=2).contains(&db)
                    && (dl > 0 || dt > 0 || dr > 0 || db > 0)
                {
                    frame = c_rect;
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
        // 避免占父窗 ≥ 94% 面积的单层包装子窗抢占整窗吸附或引发 1-2px 跳变
        let area = i64::from(clipped.width()) * i64::from(clipped.height());
        if area * 100 >= ctx.parent_area * 94 {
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
    latest_chain: Option<(isize, Vec<PhysicalRect>)>,
    in_probe: bool,
    shutdown: bool,
}

/// 基于目标窗口句柄的异步 UI Automation 子控件候选链探测器（仅在截图会话存活期间运行，Drop 即刻唤醒回收）
///
/// @description 接收 Z-Order 命中的最顶层目标窗口 `hwnd` 与鼠标坐标，通过 `ElementFromHandle(hwnd)` + `ControlViewWalker`
///              按前景绘制序（Last→Previous）做有界下探，过滤离屏元素并跳过空透明遮罩，输出由深到浅候选链供冻结底图视觉验证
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

    /// 非阻塞读取最近一次异步探测到的 `(所属顶层窗口 hwnd, 由深到浅子控件候选链)`
    pub fn latest_candidates(&self) -> Option<(isize, Vec<PhysicalRect>)> {
        let (lock, _) = &*self.shared;
        lock.try_lock().ok().and_then(|g| g.latest_chain.clone())
    }
}

impl Drop for AsyncUiaProber {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        let mut can_join_fast = false;
        if let Ok(mut guard) = lock.lock() {
            guard.shutdown = true;
            can_join_fast = !guard.in_probe;
            cvar.notify_all();
        }
        // 当探测线程处于空闲等待态（!in_probe）时毫秒级同步 join 确保 COM/UIA 资源在工作集回收前彻底释放；
        // 若正处于慢跨进程 COM 调用中则不阻塞主 UI 消息泵，由后台线程自行退出回收
        if let Some(worker) = self.worker.take() {
            if can_join_fast {
                let _ = worker.join();
            }
        }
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
                let req = guard.pending_request.take();
                if req.is_some() {
                    guard.in_probe = true;
                }
                req
            };

            let Some((target_hwnd, pt)) = target_req else {
                continue;
            };

            // SAFETY: 直接从 Z-Order 命中的目标句柄出发按前景绘制序下探，完全绕开本进程全屏置顶遮罩
            let chain = unsafe { probe_frontmost_uia_chain(&uia, &walker, target_hwnd, pt) };
            let next_val = if chain.is_empty() {
                None
            } else {
                Some((target_hwnd, chain))
            };

            if let Ok(mut guard) = lock.lock() {
                guard.in_probe = false;
                if guard.shutdown {
                    break;
                }
                if guard.latest_chain != next_val {
                    guard.latest_chain = next_val;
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

/// 判断 UIA 节点是否为通用结构容器（网页 `<div>`/布局面板，本身可能透明不可见，需优先下探子节点）
fn is_generic_container_control(ctrl_type: windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID) -> bool {
    ctrl_type == UIA_GroupControlTypeId
        || ctrl_type == UIA_PaneControlTypeId
        || ctrl_type == UIA_CustomControlTypeId
        || ctrl_type == UIA_DocumentControlTypeId
}

/// 按前景绘制序（Last→Previous）在指定窗口的 UIA 控件树内做有界 DFS，输出从深到浅的嵌套候选矩形链
///
/// 关键机制（根治网页 Modal 弹窗被底层 `<div>` 穿切抢占的问题）：
/// 1) 过滤 `CurrentIsOffscreen == true` 的隐藏/滚动离屏元素；
/// 2) 兄弟节点从后往前（Last→Previous）遍历，天然优先命中后绘制的前景 Modal 弹窗/浮层而非底层被遮挡页面；
/// 3) 对占满父容器且无命中子元素的空透明容器（如空 toast 浮层）自动穿透跳过，一旦在前景子树命中有效控件即截断不穿透底层。
unsafe fn probe_frontmost_uia_chain(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    target_hwnd: isize,
    pt: PhysicalPoint,
) -> Vec<PhysicalRect> {
    // SAFETY: 通过 HWND 获取目标顶层窗口的 UIA 根节点
    let Ok(root) = (unsafe { uia.ElementFromHandle(HWND(target_hwnd as *mut c_void)) }) else {
        return Vec::new();
    };
    let root_rect = unsafe { root.CurrentBoundingRectangle() }
        .ok()
        .map(|rc| PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom))
        .unwrap_or_default();

    let mut chain = Vec::with_capacity(MAX_UIA_CHAIN);
    let mut visits = 0usize;
    // SAFETY: 有界递归 DFS，受 MAX_UIA_DEPTH 与 MAX_UIA_VISITS 严格封顶
    unsafe {
        dfs_frontmost_children(walker, &root, root_rect, pt, 0, &mut visits, &mut chain);
    }
    // 反转为「由深到浅」顺序，便于 core 视觉校验器优先选取最深且具备真实像素边界的控件
    chain.reverse();
    chain.truncate(MAX_UIA_CHAIN);
    chain
}

unsafe fn dfs_frontmost_children(
    walker: &IUIAutomationTreeWalker,
    parent: &IUIAutomationElement,
    parent_rect: PhysicalRect,
    pt: PhysicalPoint,
    depth: usize,
    visits: &mut usize,
    out_chain: &mut Vec<PhysicalRect>,
) -> bool {
    if depth >= MAX_UIA_DEPTH || *visits >= MAX_UIA_VISITS {
        return false;
    }

    let parent_area = i64::from(parent_rect.width().max(1)) * i64::from(parent_rect.height().max(1));
    // SAFETY: 从最后一个子节点向前遍历（与浏览器/WPF/WinUI 视觉绘制 Z-Order 一致）
    let mut child_opt = unsafe { walker.GetLastChildElement(parent) }.ok();

    while let Some(child) = child_opt {
        *visits += 1;
        if *visits >= MAX_UIA_VISITS {
            break;
        }

        // SAFETY: 读取离屏状态、包围盒与控件类型
        let offscreen = unsafe { child.CurrentIsOffscreen() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if !offscreen {
            if let Ok(rc) = unsafe { child.CurrentBoundingRectangle() } {
                let rect = PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom);
                if rect.width() >= 12 && rect.height() >= 12 && rect.contains(pt) {
                    let area = i64::from(rect.width()) * i64::from(rect.height());
                    let is_generic = unsafe { child.CurrentControlType() }
                        .map(is_generic_container_control)
                        .unwrap_or(true);
                    let nearly_full_parent = area * 100 >= parent_area * 95;

                    let before_len = out_chain.len();
                    if !nearly_full_parent && out_chain.last() != Some(&rect) {
                        out_chain.push(rect);
                    }

                    let descended = unsafe {
                        dfs_frontmost_children(
                            walker,
                            &child,
                            rect,
                            pt,
                            depth + 1,
                            visits,
                            out_chain,
                        )
                    };

                    if descended || out_chain.len() > before_len {
                        // 已在前景分支命中有效子控件或非全屏具体元素：立即截断，绝不穿透至被遮挡的更早 DOM 兄弟
                        return true;
                    }

                    if !is_generic {
                        // 具体叶子控件（即使占满父区域）直接命中并截断
                        if out_chain.last() != Some(&rect) {
                            out_chain.push(rect);
                        }
                        return true;
                    }
                    // 否则属于占满父容器且无子元素命中的空透明容器（如空 toast 浮层），穿透继续检查其下方前一个兄弟
                }
            }
        }

        // SAFETY: 前移至视觉层级的下一个兄弟节点
        child_opt = unsafe { walker.GetPreviousSiblingElement(&child) }.ok();
    }

    false
}
