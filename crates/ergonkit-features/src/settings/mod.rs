//! 按需原生设置窗口与诊断面板业务域导出
//!
//! @description 暴露共享应用运行时状态与按需设置窗打开入口
//! @author Ahxin
//! @date 2026-12-28

pub mod window;

pub use window::{build_shared_state, open_or_activate_settings_window, AppSharedState, SettingsTab};
