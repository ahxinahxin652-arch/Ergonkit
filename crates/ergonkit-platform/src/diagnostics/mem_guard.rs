//! 进程内存工作集、活跃可见窗计数与 GDI / USER / 内核句柄健康采样器
//!
//! @description 调用 GetProcessMemoryInfo (PROCESS_MEMORY_COUNTERS_EX2)、GetGuiResources 与 GetProcessHandleCount
//!              实时采集专用工作集（对齐任务管理器）、总工作集、私有提交字节与句柄数；
//!              通过原子活跃窗租约 `VisibleWindowLease` 精准识别「真正归零进入托盘静默态」，
//!              避免在设置窗或其他贴图仍存活时暴力调用 `EmptyWorkingSet` 引发无谓软缺页抖动与重复修剪
//! @author Ahxin
//! @date 2026-12-30

use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};

use ergonkit_core::common::ResourceHealthSnapshot;
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS,
};

/// 当前进程内存活的可见业务窗口总数（设置窗 + 截图遮罩 + 桌面贴图 + 贴图悬浮工具栏）
static ACTIVE_VISIBLE_WINDOWS: AtomicUsize = AtomicUsize::new(0);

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

/// 无条件修剪当前进程闲置工作集页（供启动初始化完成或显式强修剪调用）
pub fn trim_process_working_set() {
    // SAFETY: GetCurrentProcess 返回有效当前进程伪句柄，EmptyWorkingSet 安全通知系统回收冷页
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// 仅当进程已无任何存活可见窗口（真正回归托盘静默态）时执行单次工作集修剪，返回是否实际触发
///
/// 当设置窗或其它贴图仍在打开状态时跳过 `EmptyWorkingSet`，避免误逐出正在使用的 UI 热页造成软缺页卡顿；
/// 真实大块堆内存与 GPU 显存已通过 `Vec::shrink_to_fit` 与 `IDXGIDevice3::Trim` 即时归还。
pub fn trim_working_set_if_idle() -> bool {
    if active_visible_windows() == 0 {
        trim_process_working_set();
        true
    } else {
        false
    }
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
