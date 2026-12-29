//! 极速截图、轻量标注与桌面贴图业务编排子域导出
//!
//! @description 导出截图会话协调器 ScreenshotCoordinator、悬浮标注工具栏控制器、贴图会话与桌面贴图管理器 PinWindowManager
//! @author Ahxin
//! @date 2026-12-29

pub mod pin_manager;
pub mod pin_session;
pub mod session;
pub mod toolbar;

pub use pin_manager::PinWindowManager;
pub use session::ScreenshotCoordinator;
pub use toolbar::AnnotationToolbar;
