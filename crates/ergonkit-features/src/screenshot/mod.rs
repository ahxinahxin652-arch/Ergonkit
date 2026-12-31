//! 极速截图、轻量标注与桌面贴图业务编排子域导出
//!
//! @description 导出截图会话协调器 ScreenshotCoordinator、悬浮标注工具栏控制器、贴图会话与桌面贴图管理器 PinWindowManager，
//!              并提供截屏与贴图共享的紧凑方向键微调/加速驱动器（零重复常量与零堆分配）
//! @author Ahxin
//! @date 2026-12-31

pub mod pin_manager;
pub mod pin_session;
pub mod session;
pub mod toolbar;

use ergonkit_core::screenshot::{PinKeyMoveState, PinMoveDirection};

pub use pin_manager::PinWindowManager;
pub use session::ScreenshotCoordinator;
pub use toolbar::AnnotationToolbar;

pub(crate) const VK_LEFT: u32 = 0x25;
pub(crate) const VK_UP: u32 = 0x26;
pub(crate) const VK_RIGHT: u32 = 0x27;
pub(crate) const VK_DOWN: u32 = 0x28;

/// 将 Win32 方向键虚拟键码统一映射为 `PinMoveDirection`（截屏与贴图共享单一实现）
#[inline]
pub(crate) const fn vk_to_move_direction(vk: u32) -> Option<PinMoveDirection> {
    match vk {
        VK_LEFT => Some(PinMoveDirection::Left),
        VK_RIGHT => Some(PinMoveDirection::Right),
        VK_UP => Some(PinMoveDirection::Up),
        VK_DOWN => Some(PinMoveDirection::Down),
        _ => None,
    }
}

/// 截屏微调与贴图移动共享的紧凑方向键加速驱动器（零堆分配，复用同一套 `PinKeyMoveState` 动力学参数）
///
/// @description 将方向键按下/抬起/定时推进、刷新率帧间隔（1 字节 `u8`）与撞边轴清零收敛为一处，
///              消除 `session.rs` 与 `pin_session.rs` 之间的重复字段与编排样板代码
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, Copy)]
pub(crate) struct KeyMoveDriver {
    state: PinKeyMoveState,
    frame_ms: u8,
}

impl Default for KeyMoveDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyMoveDriver {
    pub(crate) const fn new() -> Self {
        Self {
            state: PinKeyMoveState::new(),
            frame_ms: 16,
        }
    }

    #[inline]
    pub(crate) const fn is_active(&self) -> bool {
        self.state.is_active()
    }

    #[inline]
    pub(crate) fn set_frame_ms(&mut self, frame_ms: u32) {
        self.frame_ms = frame_ms.clamp(4, 16) as u8;
    }

    pub(crate) fn on_key_down(
        &mut self,
        dir: PinMoveDirection,
        is_repeat: bool,
        shift_step: bool,
        now_us: u64,
    ) -> ((i32, i32), Option<u32>) {
        let delta = self.state.on_key_down(dir, is_repeat, shift_step, now_us);
        let timer = self
            .state
            .suggested_timer_ms(now_us, u32::from(self.frame_ms));
        (delta, timer)
    }

    pub(crate) fn on_key_up(&mut self, dir: PinMoveDirection, now_us: u64) -> Option<u32> {
        self.state.on_key_up(dir, now_us);
        self.state
            .suggested_timer_ms(now_us, u32::from(self.frame_ms))
    }

    pub(crate) fn on_timer(&mut self, live_arrow_mask: u8, now_us: u64) -> ((i32, i32), Option<u32>) {
        self.state.sync_held_mask(live_arrow_mask, now_us);
        let delta = self.state.tick(now_us);
        let timer = self
            .state
            .suggested_timer_ms(now_us, u32::from(self.frame_ms));
        (delta, timer)
    }

    #[inline]
    pub(crate) fn clear_blocked_axis(&mut self, blocked_x: bool, blocked_y: bool) {
        self.state.clear_blocked_axis(blocked_x, blocked_y);
    }

    #[inline]
    pub(crate) fn reset(&mut self) {
        self.state.reset();
    }
}
