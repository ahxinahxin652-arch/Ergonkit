//! 通用基础类型、配置 Schema、性能直方图与日志模型子域
//!
//! @description 导出强类型虚拟桌面坐标、可测试时钟抽象、结构化错误、配置迁移器与诊断快照格式化器
//! @author Ahxin
//! @date 2026-12-28

pub mod clock;
pub mod config;
pub mod coords;
pub mod error;
pub mod i18n;
pub mod log_model;
pub mod metrics;

pub use clock::{Clock, DateTimeParts, FakeClock};
pub use config::{
    AppConfig, AutostartMode, ClickerConfig, ConfigMigrator, GeneralConfig, GestureConfig,
    HotkeySlot, HotkeySpec, LogConfig, MigrationOutcome, ScreenshotConfig, ThemeMode,
    WheelGestureAction, CLICKER_SAFE_MIN_INTERVAL_MS, CURRENT_SCHEMA_VERSION,
};
pub use coords::{
    dip_to_physical, dpi_scale, virtual_desktop_bounds, DipPoint, DipRect, MonitorInfo,
    PhysicalPoint, PhysicalRect, PhysicalSize, STANDARD_DPI,
};
pub use error::{ErgonError, ErgonResult};
pub use i18n::{AppLanguage, LocaleCatalog, TextKey};
pub use log_model::{
    DiagnosticsFormatter, DiagnosticsSnapshot, HookLatencyStats, LogDomain, LogLevel, LogRecord,
    ResourceHealthSnapshot, LOG_MESSAGE_CAPACITY,
};
pub use metrics::{HandleLeakDetector, LatencyHistogram, HOOK_SLOW_THRESHOLD_US};
