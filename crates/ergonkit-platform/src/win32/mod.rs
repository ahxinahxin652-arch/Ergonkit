//! Win32 系统宿主、托盘、热键、路径与自愈子域导出
//!
//! @description 集中导出 RAII 守卫、QPC 时钟、单实例互斥、配置原子读写、权限/版本查询、全局热键、托盘与原生 Fluent 窗口宿主
//! @author Ahxin
//! @date 2026-12-28

pub mod clock;
pub mod hotkey;
pub mod paths;
pub mod raii;
pub mod single_instance;
pub mod system_events;
pub mod tray;
pub mod uipi;
pub mod window_host;

pub use clock::SystemClock;
pub use hotkey::{HotkeyAction, HotkeyManager};
pub use paths::{
    atomic_write_utf8, load_or_init_config, open_in_explorer, save_config, AppPaths,
};
pub use raii::{ComGuard, OwnedHandle, OwnedHook, OwnedIcon, OwnedMenu};
pub use single_instance::{activate_window_message_id, SingleInstanceGuard};
pub use system_events::{enumerate_monitors, is_system_dark_mode};
pub use tray::{TrayHost, TrayMenuCommand};
pub use uipi::{is_current_process_elevated, query_windows_version, WindowsVersionInfo};
pub use window_host::{
    create_fluent_window, run_tray_host_loop, FluentWindowDelegate, FluentWindowHandle, HostEvent,
    HostEventHandler, HostRuntimeContext,
};
