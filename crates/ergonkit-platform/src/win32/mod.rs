//! Win32 系统宿主、托盘、热键、截图遮罩、贴图窗与路径子域导出
//!
//! @description 集中导出 RAII 守卫、QPC 时钟、单实例互斥、配置原子读写、权限/版本查询、全局热键、托盘、原生设置窗、截图遮罩窗与贴图窗宿主
//! @author Ahxin
//! @date 2026-12-28

pub mod clock;
pub mod hotkey;
pub mod overlay_host;
pub mod paths;
pub mod pin_host;
pub mod raii;
pub mod single_instance;
pub mod system_events;
pub mod tray;
pub mod uipi;
pub mod window_host;

pub use crate::graphics::AsyncUiaProber;
pub use clock::SystemClock;
pub use hotkey::{HotkeyAction, HotkeyManager};
pub use overlay_host::{
    create_screenshot_overlay_window, KeyModifiers, OverlayCanvas, OverlayCursor, OverlayResponse,
    OverlayWindowDelegate, OverlayWindowHandle, WM_OVERLAY_UIA_UPDATED,
};
pub use paths::{
    atomic_write_utf8, load_or_init_config, open_in_explorer, save_config, AppPaths,
};
pub use pin_host::{create_pin_window, PinLifecycleListener, PinWindowHandle};
pub use raii::{ComGuard, OwnedHandle, OwnedHook, OwnedIcon, OwnedMenu};
pub use single_instance::{activate_window_message_id, SingleInstanceGuard};
pub use system_events::{enumerate_monitors, is_system_dark_mode};
pub use tray::{TrayHost, TrayMenuCommand};
pub use uipi::{is_current_process_elevated, query_windows_version, WindowsVersionInfo};
pub use window_host::{
    create_fluent_window, run_tray_host_loop, FluentWindowDelegate, FluentWindowHandle, HostEvent,
    HostEventHandler, HostRuntimeContext,
};
