//! 异步日志管线、资源健康采样与诊断快照导出子域
//!
//! @description 汇总三维度观测底座，确保性能热点、业务逻辑与内存句柄泄露可第一时间定位
//! @author Ahxin
//! @date 2026-12-28

pub mod async_logger;
pub mod mem_guard;
pub mod snapshot_exporter;

pub use async_logger::{AsyncLogger, LoggerGuard};
pub use mem_guard::{
    active_visible_windows, compact_process_heap, sample_resource_health,
    trim_after_heavy_session, trim_process_working_set, trim_working_set_if_idle,
    VisibleWindowLease,
};
pub use snapshot_exporter::{export_diagnostics_snapshot, DiagnosticsExportContext};
