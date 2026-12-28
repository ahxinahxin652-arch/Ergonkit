//! 对数分桶性能直方图与句柄泄露判定器
//!
//! @description 提供零堆分配的对数分桶延迟统计（支持 P50/P95/P99 与 >500us 慢事件计数）以及窗口开关句柄单调净增泄露告警器
//! @author Ahxin
//! @date 2026-12-28

use std::sync::atomic::{AtomicU64, Ordering};

use super::log_model::{HookLatencyStats, ResourceHealthSnapshot};

/// 慢回调告警阈值（微秒）
pub const HOOK_SLOW_THRESHOLD_US: u64 = 500;

/// 分桶上界（微秒），覆盖 1 us ~ 100 ms+ 范围
const BUCKET_BOUNDS_US: [u64; 16] = [
    2, 5, 10, 20, 40, 60, 100, 150, 200, 350, 500, 1_000, 2_000, 5_000, 10_000, u64::MAX,
];

/// 无锁对数分桶延迟直方图
///
/// @description 仅供微秒级性能采样使用，原子更新零互斥锁，适配高优先级 Hook 线程直接写入
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug)]
pub struct LatencyHistogram {
    buckets: [AtomicU64; 16],
    total: AtomicU64,
    max_us: AtomicU64,
    slow_over_500us: AtomicU64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyHistogram {
    pub const fn new() -> Self {
        Self {
            buckets: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            total: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
            slow_over_500us: AtomicU64::new(0),
        }
    }

    /// 记录单次微秒耗时（完全无锁），返回是否超过 500 µs 慢阈值
    pub fn record_us(&self, elapsed_us: u64) -> bool {
        let idx = bucket_index(elapsed_us);
        self.buckets[idx].fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
        self.max_us.fetch_max(elapsed_us, Ordering::Relaxed);
        if elapsed_us > HOOK_SLOW_THRESHOLD_US {
            self.slow_over_500us.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// 生成当前分位数统计快照
    pub fn snapshot(&self) -> HookLatencyStats {
        let total = self.total.load(Ordering::Relaxed);
        let max_us = self.max_us.load(Ordering::Relaxed);
        let slow = self.slow_over_500us.load(Ordering::Relaxed);
        if total == 0 {
            return HookLatencyStats::default();
        }
        let mut counts = [0u64; 16];
        for (i, b) in self.buckets.iter().enumerate() {
            counts[i] = b.load(Ordering::Relaxed);
        }
        HookLatencyStats {
            samples: total,
            p50_us: percentile_from_buckets(&counts, total, 50, max_us),
            p95_us: percentile_from_buckets(&counts, total, 95, max_us),
            p99_us: percentile_from_buckets(&counts, total, 99, max_us),
            max_us,
            slow_events_over_500us: slow,
        }
    }
}

fn bucket_index(us: u64) -> usize {
    for (idx, &bound) in BUCKET_BOUNDS_US.iter().enumerate() {
        if us <= bound {
            return idx;
        }
    }
    BUCKET_BOUNDS_US.len() - 1
}

fn percentile_from_buckets(counts: &[u64; 16], total: u64, pct: u64, max_us: u64) -> u64 {
    let target = (total.saturating_mul(pct)).div_ceil(100).max(1);
    let mut running = 0u64;
    for (idx, &count) in counts.iter().enumerate() {
        running = running.saturating_add(count);
        if running >= target {
            let bound = BUCKET_BOUNDS_US[idx];
            return bound.min(max_us);
        }
    }
    max_us
}

/// 窗口开关句柄单调净增检测器
///
/// @description 记录每次关闭重型窗口后的 GDI/USER 对象数量；若连续 3 次采样呈严格单调递增则触发疑似泄露告警
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Default)]
pub struct HandleLeakDetector {
    last_gdi: Option<u32>,
    last_user: Option<u32>,
    gdi_increase_streak: u32,
    user_increase_streak: u32,
}

impl HandleLeakDetector {
    pub const fn new() -> Self {
        Self {
            last_gdi: None,
            last_user: None,
            gdi_increase_streak: 0,
            user_increase_streak: 0,
        }
    }

    /// 喂入一次关窗释放后的资源采样，返回是否命中连续 3 次单调递增疑似泄露告警
    pub fn record_after_close(&mut self, snap: ResourceHealthSnapshot) -> bool {
        if let Some(prev) = self.last_gdi {
            if snap.gdi_objects > prev {
                self.gdi_increase_streak = self.gdi_increase_streak.saturating_add(1);
            } else {
                self.gdi_increase_streak = 0;
            }
        }
        if let Some(prev) = self.last_user {
            if snap.user_objects > prev {
                self.user_increase_streak = self.user_increase_streak.saturating_add(1);
            } else {
                self.user_increase_streak = 0;
            }
        }
        self.last_gdi = Some(snap.gdi_objects);
        self.last_user = Some(snap.user_objects);
        self.gdi_increase_streak >= 3 || self.user_increase_streak >= 3
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn latency_histogram_computes_percentiles_and_slow_count() {
        let hist = LatencyHistogram::new();
        for _ in 0..90 {
            assert!(!hist.record_us(15));
        }
        for _ in 0..9 {
            assert!(!hist.record_us(80));
        }
        assert!(hist.record_us(650));

        let stats = hist.snapshot();
        assert_eq!(stats.samples, 100);
        assert_eq!(stats.p50_us, 20);
        assert_eq!(stats.p95_us, 100);
        assert_eq!(stats.p99_us, 100);
        assert_eq!(stats.max_us, 650);
        assert_eq!(stats.slow_events_over_500us, 1);
    }

    #[test]
    fn handle_leak_detector_triggers_only_on_three_consecutive_increases() {
        let mut detector = HandleLeakDetector::new();
        let make = |gdi: u32, user: u32| ResourceHealthSnapshot {
            gdi_objects: gdi,
            user_objects: user,
            ..Default::default()
        };

        assert!(!detector.record_after_close(make(20, 10)));
        assert!(!detector.record_after_close(make(21, 10)));
        assert!(!detector.record_after_close(make(22, 10)));
        // 第 3 次连续增长触发疑似泄露
        assert!(detector.record_after_close(make(23, 10)));
        // 稳定或回落后清零
        assert!(!detector.record_after_close(make(23, 10)));
    }
}
