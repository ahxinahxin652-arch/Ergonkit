//! 进程内存工作集、活跃可见窗计数与 GDI / USER / 内核句柄健康采样器
//!
//! @description 调用 GetProcessMemoryInfo (PROCESS_MEMORY_COUNTERS_EX2)、GetGuiResources 与 GetProcessHandleCount
//!              实时采集专用工作集（对齐任务管理器）、总工作集、私有提交字节与句柄数；
//!              通过原子活跃窗租约 `VisibleWindowLease`、进程堆压缩 `HeapCompact` 与重型会话冷页精准回收
//!              `trim_after_heavy_session`：在静默托盘态保持 `< 1.5 MB`，在设置窗打开期间也能把截图/贴图留下的
//!              驱动/WIC/UIA/LFH 死冷页全部扫出工作集并即刻温和保活设置窗热页（稳态回归 `~10 MB`）
//! @author Ahxin
//! @date 2026-12-30

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use ergonkit_core::common::ResourceHealthSnapshot;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// 轻量设置窗口异步重绘通知消息（与 `window_host::WM_FLUENT_INVALIDATE` 保持严格一致）
pub(crate) const WM_LIGHTWEIGHT_UI_WARM_REPAINT: u32 = WM_APP + 42;

/// 当前进程内存活的可见业务窗口总数（设置窗 + 截图遮罩 + 桌面贴图 + 贴图悬浮工具栏）
static ACTIVE_VISIBLE_WINDOWS: AtomicUsize = AtomicUsize::new(0);
/// 当前存活的轻量 Fluent 设置窗口句柄（用于重型 GPU 会话冷页扫除后立即保活 UI 热页）
static ACTIVE_LIGHTWEIGHT_UI_HWND: AtomicIsize = AtomicIsize::new(0);

/// 活跃可见窗口 RAII 租约（构造 +1，Drop -1，杜绝异常路径计数泄露）
///
/// @description 绑定至每个可见 Win32 窗口内部状态，用于在销毁归零后精准触发单次静默工作集修剪
/// @author Ahxin
/// @date 2026-12-30
#[derive(Debug)]
pub struct VisibleWindowLease {
    _private: (),
}

impl VisibleWindowLease {
    pub fn acquire() -> Self {
        ACTIVE_VISIBLE_WINDOWS.fetch_add(1, Ordering::AcqRel);
        Self { _private: () }
    }
}

impl Drop for VisibleWindowLease {
    fn drop(&mut self) {
        ACTIVE_VISIBLE_WINDOWS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 查询当前进程存活的可见业务窗口数量
pub fn active_visible_windows() -> usize {
    ACTIVE_VISIBLE_WINDOWS.load(Ordering::Acquire)
}

/// 登记当前活跃的轻量 Fluent 设置窗句柄（供重型会话扫除死冷页后温和唤醒热页）
pub(crate) fn register_lightweight_ui_hwnd(raw_hwnd: isize) {
    ACTIVE_LIGHTWEIGHT_UI_HWND.store(raw_hwnd, Ordering::Release);
}

/// 注销即将销毁的轻量 Fluent 设置窗句柄（CAS 防误清其他窗口）
pub(crate) fn unregister_lightweight_ui_hwnd(raw_hwnd: isize) {
    let _ = ACTIVE_LIGHTWEIGHT_UI_HWND.compare_exchange(
        raw_hwnd,
        0,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

/// 合并并尝试向操作系统去提交当前默认进程堆的闲置块（零卡顿、可安全在任意时刻调用）
pub fn compact_process_heap() {
    // SAFETY: GetProcessHeap 与 HeapCompact 为进程默认堆只读/合并维护调用，无副作用
    unsafe {
        if let Ok(heap) = GetProcessHeap() {
            let _ = HeapCompact(heap, HEAP_FLAGS(0));
        }
    }
}

/// 无条件修剪当前进程闲置工作集页（供启动初始化完成或显式强修剪调用）
pub fn trim_process_working_set() {
    compact_process_heap();
    // SAFETY: GetCurrentProcess 返回有效当前进程伪句柄，EmptyWorkingSet 安全通知系统回收冷页
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// 仅当进程已无任何存活可见窗口（真正回归托盘静默态）时执行单次工作集修剪，返回是否实际触发
pub fn trim_working_set_if_idle() -> bool {
    if active_visible_windows() == 0 {
        trim_process_working_set();
        true
    } else {
        compact_process_heap();
        false
    }
}

/// 重型图形会话（截图遮罩或最后一张桌面贴图）销毁完毕后的精准冷页与堆回收
///
/// - 当仍有其它贴图或遮罩持有 GPU 后端（`gpu_backend_idle == false`）时仅合并进程堆，绝不干扰在用贴图；
/// - 当共享 GPU 后端已彻底冲洗归零（`gpu_backend_idle == true`）时：
///   执行 `HeapCompact` + `EmptyWorkingSet` 一次性扫除 D3D11/显卡驱动/WIC/UIA/COM RPC/LFH 留下的死冷页；
///   若此时设置 UI 窗仍在打开，立即投递一次轻量保活重绘消息（`< 1 ms` 从 Standby 软缺页拉回约 `~10 MB` UI 热页，
///   而 5–10 MB 驱动与 UIA 死冷页永久留在备用列表不再占据专用工作集）。
pub fn trim_after_heavy_session(gpu_backend_idle: bool) -> bool {
    if !gpu_backend_idle {
        compact_process_heap();
        return false;
    }

    trim_process_working_set();

    if active_visible_windows() > 0 {
        let ui_raw = ACTIVE_LIGHTWEIGHT_UI_HWND.load(Ordering::Acquire);
        if ui_raw != 0 {
            let hwnd = HWND(ui_raw as *mut c_void);
            // SAFETY: 异步投递轻量自绘消息，让活跃设置窗仅拉回自身热页而冷驱动页留在 Standby
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_LIGHTWEIGHT_UI_WARM_REPAINT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
    true
}

/// 采集当前进程专用工作集（对齐任务管理器）、总工作集、私有提交字节、GDI/USER 对象数与总句柄数
pub fn sample_resource_health() -> ResourceHealthSnapshot {
    // SAFETY: GetCurrentProcess 返回当前进程伪句柄，零所有权释放需求
    let process = unsafe { GetCurrentProcess() };

    let mut counters_ex2 = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    // SAFETY: Win10 RS3+ / Win11 原生支持 PROCESS_MEMORY_COUNTERS_EX2 直接返回 PrivateWorkingSetSize
    let ex2_ok = unsafe {
        GetProcessMemoryInfo(
            process,
            (&mut counters_ex2 as *mut PROCESS_MEMORY_COUNTERS_EX2)
                .cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        )
    };

    let (private_working_set_kb, working_set_kb, private_bytes_kb) = if ex2_ok.is_ok() {
        (
            (counters_ex2.PrivateWorkingSetSize as u64) / 1024,
            (counters_ex2.WorkingSetSize as u64) / 1024,
            (counters_ex2.PrivateUsage as u64) / 1024,
        )
    } else {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: 兼容回退至 PROCESS_MEMORY_COUNTERS_EX
        let mem_ok = unsafe {
            GetProcessMemoryInfo(
                process,
                (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX)
                    .cast::<PROCESS_MEMORY_COUNTERS>(),
                size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
        };
        if mem_ok.is_ok() {
            let ws = (counters.WorkingSetSize as u64) / 1024;
            (ws, ws, (counters.PrivateUsage as u64) / 1024)
        } else {
            (0, 0, 0)
        }
    };

    // SAFETY: process 为有效当前进程伪句柄，查询 GDI 与 USER 句柄计数无副作用
    let gdi_objects = unsafe { GetGuiResources(process, GR_GDIOBJECTS) };
    // SAFETY: 同上，查询当前进程 USER 句柄计数
    let user_objects = unsafe { GetGuiResources(process, GR_USEROBJECTS) };

    let mut handle_count = 0u32;
    // SAFETY: process 为有效当前进程伪句柄，写入栈上有效 u32
    let _ = unsafe { GetProcessHandleCount(process, &mut handle_count) };

    ResourceHealthSnapshot {
        private_working_set_kb,
        working_set_kb,
        private_bytes_kb,
        gdi_objects,
        user_objects,
        handle_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_window_lease_tracks_active_count_and_guards_idle_trim() {
        let baseline = active_visible_windows();
        let w1 = VisibleWindowLease::acquire();
        assert_eq!(active_visible_windows(), baseline + 1);
        assert!(!trim_working_set_if_idle());
        // GPU 未归零时重型会话回收应安全跳过工作集逐出
        assert!(!trim_after_heavy_session(false));
        // GPU 已归零时即使存在轻量设置窗也应允许扫除死冷页
        assert!(trim_after_heavy_session(true));

        let w2 = VisibleWindowLease::acquire();
        assert_eq!(active_visible_windows(), baseline + 2);
        assert!(!trim_working_set_if_idle());

        drop(w1);
        assert_eq!(active_visible_windows(), baseline + 1);
        assert!(!trim_working_set_if_idle());

        drop(w2);
        assert_eq!(active_visible_windows(), baseline);
        if baseline == 0 {
            assert!(trim_working_set_if_idle());
        }
    }
}
