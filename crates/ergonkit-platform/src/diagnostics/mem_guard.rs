//! 进程内存工作集与 GDI / USER / 内核句柄健康采样器
//!
//! @description 调用 GetProcessMemoryInfo (PROCESS_MEMORY_COUNTERS_EX2)、GetGuiResources 与 GetProcessHandleCount
//!              实时采集专用工作集（对齐任务管理器）、总工作集、私有提交字节与句柄数
//! @author Ahxin
//! @date 2026-12-28

use std::mem::size_of;

use ergonkit_core::common::ResourceHealthSnapshot;
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS,
};

/// 主动修剪当前进程闲置工作集页（进入托盘静默态或关闭重型窗口释放 GPU 后调用，确保常驻 Working Set 回落 < 10 MB）
pub fn trim_process_working_set() {
    // SAFETY: GetCurrentProcess 返回有效当前进程伪句柄，EmptyWorkingSet 安全通知系统回收冷页
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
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
