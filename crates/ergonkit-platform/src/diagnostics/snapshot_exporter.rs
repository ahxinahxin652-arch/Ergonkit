//! 一键全维度诊断快照导出器
//!
//! @description 汇总版本、系统环境、权限、显示器拓扑、性能直方图、内存句柄与近期尾日志，导出至 .logs/ergonkit_diagnostics_YYYYMMDD_HHMMSS.txt
//! @author Ahxin
//! @date 2026-12-28

use std::path::PathBuf;

use ergonkit_core::common::{
    Clock, DiagnosticsFormatter, DiagnosticsSnapshot, ErgonResult, HookLatencyStats, LogDomain,
    LogLevel,
};

use super::async_logger::AsyncLogger;
use super::mem_guard::sample_resource_health;
use crate::win32::clock::SystemClock;
use crate::win32::paths::{atomic_write_utf8, AppPaths};
use crate::win32::system_events::enumerate_monitors;
use crate::win32::uipi::{is_current_process_elevated, query_windows_version};

/// 导出诊断快照所需的运行时上下文参数
pub struct DiagnosticsExportContext<'a> {
    pub app_version: &'a str,
    pub version_code: u32,
    pub global_paused: bool,
    pub paths: &'a AppPaths,
    pub logger: &'a AsyncLogger,
    pub hook_stats: HookLatencyStats,
}

/// 生成并落盘全维度诊断报告 `.txt`，返回生成文件路径
pub fn export_diagnostics_snapshot(ctx: &DiagnosticsExportContext<'_>) -> ErgonResult<PathBuf> {
    let clock = SystemClock::new();
    let now = clock.local_datetime();
    let os_info = query_windows_version();
    let snapshot = DiagnosticsSnapshot {
        generated_at: now,
        app_version: ctx.app_version.to_string(),
        version_code: ctx.version_code,
        os_version: os_info.display_text,
        is_elevated: is_current_process_elevated(),
        global_paused: ctx.global_paused,
        active_log_level: ctx.logger.level(),
        dropped_log_count: ctx.logger.dropped_count(),
        config_path: ctx.paths.config_path.display().to_string(),
        logs_dir: ctx.paths.logs_dir.display().to_string(),
        monitors: enumerate_monitors(),
        health: sample_resource_health(),
        hook_stats: ctx.hook_stats,
        recent_logs: ctx.logger.recent_lines(),
    };

    let report_text = DiagnosticsFormatter::format(&snapshot);
    let file_name = format!("ergonkit_diagnostics_{}.txt", now.format_file_stamp());
    let output_path = ctx.paths.logs_dir.join(file_name);
    atomic_write_utf8(&output_path, &report_text)?;

    ctx.logger.log(
        LogLevel::Info,
        LogDomain::App,
        &format!("diagnostics_exported path={}", output_path.display()),
    );
    Ok(output_path)
}
