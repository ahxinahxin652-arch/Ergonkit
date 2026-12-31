//! Win32 系统宿主、托盘、热键、截图遮罩、贴图窗、独立悬浮工具栏与路径子域导出
//!
//! @description 集中导出 RAII 守卫、QPC 时钟、单实例互斥、配置原子读写、权限/版本查询、全局热键、
//!              托盘、原生设置窗、截图遮罩窗、贴图窗宿主与独立透明浮动工具栏窗口宿主
//! @author Ahxin
//! @date 2026-12-29

pub mod clock;
pub mod hotkey;
pub mod locale;
pub mod overlay_host;
pub mod paths;
pub mod pin_host;
pub mod pin_store;
pub mod raii;
pub mod single_instance;
pub mod system_events;
pub mod toolbar_host;
pub mod tray;
pub mod uipi;
pub mod window_host;

pub use crate::graphics::AsyncUiaProber;
pub use clock::SystemClock;
pub use hotkey::{HotkeyAction, HotkeyManager};
pub use locale::{detect_system_language, load_locale_on_demand, LocaleSource};
pub use overlay_host::{
    create_screenshot_overlay_window, read_current_key_modifiers, KeyModifiers, OverlayCanvas,
    OverlayCursor, OverlayResponse, OverlayWindowDelegate, OverlayWindowHandle,
    WM_OVERLAY_UIA_UPDATED,
};
pub use paths::{
    atomic_write_bytes, atomic_write_utf8, load_or_init_config, open_in_explorer, open_url,
    save_config, AppPaths,
};
pub use pin_host::{
    create_pin_window, PinMenuCommand, PinMenuState, PinRenderContext, PinResponse,
    PinWindowDelegate, PinWindowHandle,
};
pub use pin_store::PinGroupStore;
pub use raii::{ComGuard, OwnedHandle, OwnedHook, OwnedIcon, OwnedMenu};
pub use single_instance::{activate_window_message_id, SingleInstanceGuard};
pub use system_events::{enumerate_monitors, is_system_dark_mode};
pub use toolbar_host::{
    create_floating_toolbar_window, FloatingToolbarDelegate, FloatingToolbarHandle, ToolbarResponse,
};
pub use tray::{TrayGroupEntry, TrayHost, TrayMenuCommand};
pub use uipi::{is_current_process_elevated, query_windows_version, WindowsVersionInfo};
pub use window_host::{
    create_fluent_window, run_tray_host_loop, FluentWindowDelegate, FluentWindowHandle,
    FluentWindowOptions, HostControlHandle, HostEvent, HostEventHandler, HostRuntimeContext,
    WindowCursor,
};
