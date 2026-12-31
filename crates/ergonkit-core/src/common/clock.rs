//! 可注入时钟抽象与测试假时钟
//!
//! @description 为 ergonkit-core 及上层业务提供统一单调微秒时间与本地日历时间抽象，确保算法单测 100% 确定性可复现
//! @author Ahxin
//! @date 2026-12-28

use std::sync::atomic::{AtomicU64, Ordering};

/// 本地日历时间戳拆解结构
///
/// @description 用于日志行前缀、日志文件名按日切分与诊断报告命名
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTimeParts {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
}

impl DateTimeParts {
    /// 格式化为标准日志前缀：`YYYY-MM-DD HH:MM:SS.mmm`
    pub fn format_log_timestamp(self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millisecond
        )
    }

    /// 格式化为日期文件后缀：`YYYYMMDD`
    pub fn format_date_compact(self) -> String {
        format!("{:04}{:02}{:02}", self.year, self.month, self.day)
    }

    /// 格式化为文件名时间戳：`YYYYMMDD_HHMMSS`
    pub fn format_file_stamp(self) -> String {
        format!(
            "{:04}{:02}{:02}_{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// 转换为单调可排序的十进制紧凑时间戳（`YYYYMMDDHHMMSSmmm`，纯常量零分配）
    pub const fn to_sortable_stamp(self) -> u64 {
        (self.year as u64) * 10_000_000_000_000
            + (self.month as u64) * 100_000_000_000
            + (self.day as u64) * 1_000_000_000
            + (self.hour as u64) * 10_000_000
            + (self.minute as u64) * 100_000
            + (self.second as u64) * 1_000
            + (self.millisecond as u64)
    }
}

/// 统一时钟接口（核心纯逻辑禁止直接调用系统时钟）
///
/// @description 提供高精度单调微秒计数与本地日期时间获取能力
/// @author Ahxin
/// @date 2026-12-28
pub trait Clock: Send + Sync {
    /// 返回单调递增微秒时间戳（生产环境基于 QPC）
    fn monotonic_us(&self) -> u64;

    /// 返回当前本地日历时间戳（用于日志与诊断文件命名）
    fn local_datetime(&self) -> DateTimeParts;
}

/// 单元测试用确定性可控时钟
///
/// @description 允许测试按微秒自由推进时间，验证超时、轮转与节拍逻辑
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug)]
pub struct FakeClock {
    now_us: AtomicU64,
    datetime: DateTimeParts,
}

impl FakeClock {
    pub const fn new(initial_us: u64, datetime: DateTimeParts) -> Self {
        Self {
            now_us: AtomicU64::new(initial_us),
            datetime,
        }
    }

    /// 向前推进指定微秒数
    pub fn advance_us(&self, delta_us: u64) {
        self.now_us.fetch_add(delta_us, Ordering::Relaxed);
    }
}

impl Clock for FakeClock {
    fn monotonic_us(&self) -> u64 {
        self.now_us.load(Ordering::Relaxed)
    }

    fn local_datetime(&self) -> DateTimeParts {
        self.datetime
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn datetime_formatting_matches_log_spec() {
        let dt = DateTimeParts {
            year: 2026,
            month: 12,
            day: 28,
            hour: 9,
            minute: 5,
            second: 4,
            millisecond: 7,
        };
        assert_eq!(dt.format_log_timestamp(), "2026-12-28 09:05:04.007");
        assert_eq!(dt.format_date_compact(), "20261228");
        assert_eq!(dt.format_file_stamp(), "20261228_090504");
    }

    #[test]
    fn fake_clock_advances_monotonically() {
        let dt = DateTimeParts {
            year: 2026,
            month: 12,
            day: 28,
            hour: 12,
            minute: 0,
            second: 0,
            millisecond: 0,
        };
        let clock = FakeClock::new(1_000, dt);
        assert_eq!(clock.monotonic_us(), 1_000);
        clock.advance_us(250);
        assert_eq!(clock.monotonic_us(), 1_250);
    }
}
