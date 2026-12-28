//! Windows 高精度 QPC 与本地日历时钟实现
//!
//! @description 基于 QueryPerformanceCounter 与 GetLocalTime 实现 ergonkit-core::common::Clock trait
//! @author Ahxin
//! @date 2026-12-28

use ergonkit_core::common::{Clock, DateTimeParts};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::GetLocalTime;

/// Windows 系统生产时钟实现
///
/// @description 缓存 QPC 频率以实现纳秒/微秒级无锁耗时采样
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    qpc_freq: i64,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemClock {
    pub fn new() -> Self {
        let mut freq = 0i64;
        // SAFETY: QueryPerformanceFrequency 写入栈上有效 i64 指针，WinXP+ 永不失败
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
        }
        Self {
            qpc_freq: freq.max(1),
        }
    }

    /// 读取原始 QPC 计数器滴答值
    pub fn qpc_now(&self) -> i64 {
        let mut counter = 0i64;
        // SAFETY: QueryPerformanceCounter 写入栈上有效 i64 指针
        unsafe {
            let _ = QueryPerformanceCounter(&mut counter);
        }
        counter
    }

    /// 将两个 QPC 滴答差值转换为微秒
    pub fn elapsed_us(&self, start_qpc: i64, end_qpc: i64) -> u64 {
        let delta = end_qpc.saturating_sub(start_qpc).max(0) as u128;
        let freq = self.qpc_freq as u128;
        ((delta * 1_000_000) / freq) as u64
    }
}

impl Clock for SystemClock {
    fn monotonic_us(&self) -> u64 {
        let now = self.qpc_now().max(0) as u128;
        let freq = self.qpc_freq as u128;
        ((now * 1_000_000) / freq) as u64
    }

    fn local_datetime(&self) -> DateTimeParts {
        // SAFETY: GetLocalTime 返回按值拷贝的 SYSTEMTIME，无外部指针借用
        let st = unsafe { GetLocalTime() };
        DateTimeParts {
            year: st.wYear,
            month: st.wMonth as u8,
            day: st.wDay as u8,
            hour: st.wHour as u8,
            minute: st.wMinute as u8,
            second: st.wSecond as u8,
            millisecond: st.wMilliseconds,
        }
    }
}
