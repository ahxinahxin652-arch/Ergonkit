//! 进程内存工作集与 GDI / USER / 内核句柄健康采样器
//!
//! @description 调用 GetProcessMemoryInfo、GetGuiResources 与 GetProcessHandleCount 实时采集常驻内存与句柄数，辅助定位窗口开关资源泄露
//! @author Ahxin
//! @date 2026-12-28

use std::mem::size_of;

use ergonkit_core::common::ResourceHealthSnapshot;
use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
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

/// 采集当前进程工作集内存、私有字节、GDI/USER 对象数与总句柄数
pub fn sample_resource_health() -> ResourceHealthSnapshot {
    // SAFETY: GetCurrentProcess 返回当前进程伪句柄，零所有权释放需求
    let process = unsafe { GetCurrentProcess() };

    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: PROCESS_MEMORY_COUNTERS_EX 头部与 PROCESS_MEMORY_COUNTERS 内存布局完全兼容，cb 已正确填写
    let mem_ok = unsafe {
        GetProcessMemoryInfo(
            process,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };

    let (working_set_kb, private_bytes_kb) = if mem_ok.is_ok() {
        (
            (counters.WorkingSetSize as u64) / 1024,
            (counters.PrivateUsage as u64) / 1024,
        )
    } else {
        (0, 0)
    };

    // SAFETY: process 为有效当前进程伪句柄，查询 GDI 与 USER 句柄计数无副作用
    let gdi_objects = unsafe { GetGuiResources(process, GR_GDIOBJECTS) };
    // SAFETY: 同上，查询当前进程 USER 句柄计数
    let user_objects = unsafe { GetGuiResources(process, GR_USEROBJECTS) };

    let mut handle_count = 0u32;
    // SAFETY: process 为有效当前进程伪句柄，写入栈上有效 u32
    let _ = unsafe { GetProcessHandleCount(process, &mut handle_count) };

    ResourceHealthSnapshot {
        working_set_kb,
        private_bytes_kb,
        gdi_objects,
        user_objects,
        handle_count,
    }
}
