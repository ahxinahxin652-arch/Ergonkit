//! 结构化日志数据模型与三维度诊断报告格式化器
//!
//! @description 提供零堆分配的定长 LogRecord（适配低级钩子零阻塞入队）、8 个标准业务域 Tag 与纯文本诊断快照格式化能力
//! @author Ahxin
//! @date 2026-12-28

use serde::{Deserialize, Serialize};

use super::clock::DateTimeParts;
use super::coords::MonitorInfo;

/// 栈上定长日志消息最大字节容量（保证零堆分配）
pub const LOG_MESSAGE_CAPACITY: usize = 256;

/// 结构化日志级别（支持运行期原子热切换）
///
/// @description 数值越小越详细，队列满时仅丢弃 Trace / Debug
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
#[repr(u8)]
pub enum LogLevel {
    Trace = 0,
    Debug = 1,
    #[default]
    Info = 2,
    Warn = 3,
    Error = 4,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Trace,
            1 => Self::Debug,
            2 => Self::Info,
            3 => Self::Warn,
            _ => Self::Error,
        }
    }

    /// 判断队列饱和时是否允许丢弃（仅丢弃低级别 TRACE / DEBUG）
    pub const fn is_droppable(self) -> bool {
        matches!(self, Self::Trace | Self::Debug)
    }
}

/// 8 个标准业务域 Tag（严格对齐 `.logs/README.md`）
///
/// @description 用于在结构化日志中快速按业务模块检索与过滤
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogDomain {
    App,
    Hook,
    Capture,
    Pin,
    Gesture,
    Clicker,
    Config,
    Ui,
}

impl LogDomain {
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::App => "APP",
            Self::Hook => "HOOK",
            Self::Capture => "CAPTURE",
            Self::Pin => "PIN",
            Self::Gesture => "GESTURE",
            Self::Clicker => "CLICKER",
            Self::Config => "CONFIG",
            Self::Ui => "UI",
        }
    }
}

/// 栈上定长日志记录（无堆分配，适合 Hook/UI 线程高频压入有界通道）
///
/// @description 超出 256 字节时按合法 UTF-8 字符边界安全截断，永不触发 Panic
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRecord {
    pub timestamp: DateTimeParts,
    pub level: LogLevel,
    pub thread_id: u32,
    pub domain: LogDomain,
    message_len: u16,
    message_buf: [u8; LOG_MESSAGE_CAPACITY],
}

impl LogRecord {
    /// 创建定长日志记录，超长消息自动按 UTF-8 字符边界安全截断
    pub fn new(
        timestamp: DateTimeParts,
        level: LogLevel,
        thread_id: u32,
        domain: LogDomain,
        message: &str,
    ) -> Self {
        let mut buf = [0u8; LOG_MESSAGE_CAPACITY];
        let bytes = message.as_bytes();
        let copy_len = if bytes.len() <= LOG_MESSAGE_CAPACITY {
            bytes.len()
        } else {
            // 沿 UTF-8 字符边界回退，确保截断结果始终合法
            let mut end = LOG_MESSAGE_CAPACITY;
            while end > 0 && !message.is_char_boundary(end) {
                end -= 1;
            }
            end
        };
        buf[..copy_len].copy_from_slice(&bytes[..copy_len]);
        Self {
            timestamp,
            level,
            thread_id,
            domain,
            message_len: copy_len as u16,
            message_buf: buf,
        }
    }

    /// 读取日志正文切片
    pub fn message(&self) -> &str {
        let len = usize::from(self.message_len).min(LOG_MESSAGE_CAPACITY);
        std::str::from_utf8(&self.message_buf[..len]).unwrap_or("")
    }

    /// 格式化为标准单行日志文本（不含末尾换行符）
    pub fn format_line(&self) -> String {
        format!(
            "{} [{}] [T:{}] [{}] {}",
            self.timestamp.format_log_timestamp(),
            self.level.as_str(),
            self.thread_id,
            self.domain.as_tag(),
            self.message()
        )
    }
}

/// 进程内存与系统句柄健康采样快照
///
/// @description 对应工作集内存、私有提交字节、GDI/USER 对象数与内核句柄总数
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourceHealthSnapshot {
    /// 与任务管理器「进程」页一致的专用工作集（Private Working Set）
    pub private_working_set_kb: u64,
    /// 含系统共享 DLL / 字体页的总工作集（WorkingSetSize）
    pub working_set_kb: u64,
    pub private_bytes_kb: u64,
    pub gdi_objects: u32,
    pub user_objects: u32,
    pub handle_count: u32,
}

impl ResourceHealthSnapshot {
    /// 专用工作集内存（单位 MB，与任务管理器一致）
    pub fn private_working_set_mb(self) -> f64 {
        let kb = if self.private_working_set_kb > 0 {
            self.private_working_set_kb
        } else {
            self.working_set_kb
        };
        kb as f64 / 1024.0
    }

    /// 总工作集内存（单位 MB，含共享 DLL）
    pub fn working_set_mb(self) -> f64 {
        self.working_set_kb as f64 / 1024.0
    }

    /// 私有提交字节（单位 MB）
    pub fn private_bytes_mb(self) -> f64 {
        self.private_bytes_kb as f64 / 1024.0
    }
}

/// Hook 回调延迟统计摘要
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HookLatencyStats {
    pub samples: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub slow_events_over_500us: u64,
}

/// 一键导出全维度诊断快照输入模型
///
/// @description 聚合版本、系统环境、进程权限、显示器拓扑、性能与内存指标及近期尾日志
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone)]
pub struct DiagnosticsSnapshot {
    pub generated_at: DateTimeParts,
    pub app_version: String,
    pub version_code: u32,
    pub os_version: String,
    pub is_elevated: bool,
    pub global_paused: bool,
    pub active_log_level: LogLevel,
    pub dropped_log_count: u64,
    pub config_path: String,
    pub logs_dir: String,
    pub monitors: Vec<MonitorInfo>,
    pub health: ResourceHealthSnapshot,
    pub hook_stats: HookLatencyStats,
    pub recent_logs: Vec<String>,
}

/// 纯文本诊断报告格式化器
///
/// @description 生成 `.logs/ergonkit_diagnostics_YYYYMMDD_HHMMSS.txt` 的结构化文本内容
/// @author Ahxin
/// @date 2026-12-28
pub struct DiagnosticsFormatter;

impl DiagnosticsFormatter {
    pub fn format(snapshot: &DiagnosticsSnapshot) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str("============================================================\n");
        out.push_str("                 Ergonkit 系统诊断快照报告\n");
        out.push_str("============================================================\n");
        out.push_str(&format!(
            "生成时间      : {}\n",
            snapshot.generated_at.format_log_timestamp()
        ));
        out.push_str(&format!(
            "应用版本      : v{} (version_code={})\n",
            snapshot.app_version, snapshot.version_code
        ));
        out.push_str(&format!("操作系统      : {}\n", snapshot.os_version));
        out.push_str(&format!(
            "进程权限      : {}\n",
            if snapshot.is_elevated {
                "管理员提权 (High IL)"
            } else {
                "标准用户权限 (Medium IL / asInvoker)"
            }
        ));
        out.push_str(&format!(
            "全局暂停      : {}\n",
            if snapshot.global_paused { "已暂停" } else { "运行中" }
        ));
        out.push_str(&format!(
            "日志级别/丢弃 : {} / dropped={}\n",
            snapshot.active_log_level.as_str(),
            snapshot.dropped_log_count
        ));
        out.push_str(&format!("配置文件路径  : {}\n", snapshot.config_path));
        out.push_str(&format!("日志目录路径  : {}\n\n", snapshot.logs_dir));

        out.push_str("[1] 内存与句柄健康采样\n");
        out.push_str(&format!(
            "  Private WS    : {:.2} MB ({} KB) [对齐任务管理器]\n",
            snapshot.health.private_working_set_mb(),
            snapshot.health.private_working_set_kb
        ));
        out.push_str(&format!(
            "  Total WS      : {:.2} MB ({} KB) [含共享系统 DLL]\n",
            snapshot.health.working_set_mb(),
            snapshot.health.working_set_kb
        ));
        out.push_str(&format!(
            "  Private Bytes : {:.2} MB ({} KB)\n",
            snapshot.health.private_bytes_mb(),
            snapshot.health.private_bytes_kb
        ));
        out.push_str(&format!(
            "  GDI Objects   : {}\n  USER Objects  : {}\n  Handle Count  : {}\n\n",
            snapshot.health.gdi_objects,
            snapshot.health.user_objects,
            snapshot.health.handle_count
        ));

        out.push_str("[2] 低级钩子回调性能直方图\n");
        out.push_str(&format!(
            "  Samples={} | P50={} us | P95={} us | P99={} us | Max={} us | >500us={}\n\n",
            snapshot.hook_stats.samples,
            snapshot.hook_stats.p50_us,
            snapshot.hook_stats.p95_us,
            snapshot.hook_stats.p99_us,
            snapshot.hook_stats.max_us,
            snapshot.hook_stats.slow_events_over_500us
        ));

        out.push_str(&format!("[3] 多屏显示器拓扑（共 {} 块）\n", snapshot.monitors.len()));
        for (idx, m) in snapshot.monitors.iter().enumerate() {
            out.push_str(&format!(
                "  #{idx} {} [{}] bounds=({}, {})..({}, {}) {}x{} dpi={} ({}%)\n",
                m.name,
                if m.is_primary { "主屏" } else { "副屏" },
                m.bounds.left,
                m.bounds.top,
                m.bounds.right,
                m.bounds.bottom,
                m.bounds.width(),
                m.bounds.height(),
                m.dpi,
                m.scale_percent()
            ));
        }
        out.push('\n');

        out.push_str(&format!(
            "[4] 最近运行日志（{} 条）\n",
            snapshot.recent_logs.len()
        ));
        if snapshot.recent_logs.is_empty() {
            out.push_str("  (暂无内存态日志记录)\n");
        } else {
            for line in &snapshot.recent_logs {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::common::coords::PhysicalRect;

    fn sample_dt() -> DateTimeParts {
        DateTimeParts {
            year: 2026,
            month: 12,
            day: 28,
            hour: 17,
            minute: 40,
            second: 12,
            millisecond: 345,
        }
    }

    #[test]
    fn log_record_truncates_chinese_safely_on_utf8_boundary() {
        let long_cn = "中".repeat(120); // 360 bytes > 256
        let rec = LogRecord::new(sample_dt(), LogLevel::Info, 42, LogDomain::App, &long_cn);
        assert!(rec.message().len() <= LOG_MESSAGE_CAPACITY);
        assert_eq!(rec.message().chars().count(), 85); // 85 * 3 = 255 bytes
        let line = rec.format_line();
        assert!(line.starts_with("2026-12-28 17:40:12.345 [INFO] [T:42] [APP] "));
    }

    #[test]
    fn diagnostics_formatter_includes_all_sections() {
        let snap = DiagnosticsSnapshot {
            generated_at: sample_dt(),
            app_version: String::from("0.1.0"),
            version_code: 2,
            os_version: String::from("Windows 11 Build 26300"),
            is_elevated: false,
            global_paused: false,
            active_log_level: LogLevel::Info,
            dropped_log_count: 0,
            config_path: String::from(r"D:\Ergonkit\config.json"),
            logs_dir: String::from(r"D:\Ergonkit\.logs"),
            monitors: vec![MonitorInfo {
                name: String::from(r"\\.\DISPLAY1"),
                bounds: PhysicalRect::new(0, 0, 2560, 1440),
                work_area: PhysicalRect::new(0, 0, 2560, 1400),
                dpi: 144,
                is_primary: true,
            }],
            health: ResourceHealthSnapshot {
                private_working_set_kb: 3_072,
                working_set_kb: 6_144,
                private_bytes_kb: 4_096,
                gdi_objects: 22,
                user_objects: 14,
                handle_count: 118,
            },
            hook_stats: HookLatencyStats {
                samples: 100,
                p50_us: 12,
                p95_us: 35,
                p99_us: 80,
                max_us: 120,
                slow_events_over_500us: 0,
            },
            recent_logs: vec![String::from("2026-12-28 17:40:12.345 [INFO] [T:1] [APP] started")],
        };

        let text = DiagnosticsFormatter::format(&snap);
        assert!(text.contains("v0.1.0 (version_code=2)"));
        assert!(text.contains("6.00 MB"));
        assert!(text.contains("P99=80 us"));
        assert!(text.contains("dpi=144 (150%)"));
        assert!(text.contains("[APP] started"));
    }
}
