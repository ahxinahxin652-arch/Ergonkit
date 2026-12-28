//! 桌面悬浮贴图变换状态机（缩放、透明度与鼠标穿透）
//!
//! @description 管理单张贴图窗口的缩放（10%–500% 围绕光标锚点无损缩放）、透明度（20%–100%）与鼠标穿透开关
//! @author Ahxin
//! @date 2026-12-28

use crate::common::{PhysicalPoint, PhysicalRect, PhysicalSize};

/// 最小缩放百分比（10%）
pub const PIN_MIN_SCALE_PCT: u32 = 10;
/// 最大缩放百分比（500%）
pub const PIN_MAX_SCALE_PCT: u32 = 500;
/// 最小不透明度百分比（20%，防止完全透明找不到贴图）
pub const PIN_MIN_OPACITY_PCT: u8 = 20;
/// 最大不透明度百分比（100%）
pub const PIN_MAX_OPACITY_PCT: u8 = 100;

/// 桌面贴图窗口几何与视觉状态机
///
/// @description 严格脱离 Win32 句柄维护贴图位置、缩放比例、不透明度与穿透标志
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinTransformState {
    pub origin: PhysicalPoint,
    pub base_size: PhysicalSize,
    pub scale_percent: u32,
    pub opacity_percent: u8,
    pub click_through: bool,
}

impl PinTransformState {
    pub fn new(origin: PhysicalPoint, base_size: PhysicalSize) -> Self {
        Self {
            origin,
            base_size: PhysicalSize::new(base_size.width.max(16), base_size.height.max(16)),
            scale_percent: 100,
            opacity_percent: 100,
            click_through: false,
        }
    }

    /// 计算当前缩放后的物理窗口尺寸
    pub fn current_size(self) -> PhysicalSize {
        let w = ((u64::from(self.base_size.width) * u64::from(self.scale_percent)) / 100).max(24)
            as u32;
        let h = ((u64::from(self.base_size.height) * u64::from(self.scale_percent)) / 100).max(24)
            as u32;
        PhysicalSize::new(w, h)
    }

    /// 当前贴图屏幕物理矩形
    pub fn bounds(self) -> PhysicalRect {
        PhysicalRect::from_origin_size(self.origin, self.current_size())
    }

    /// 围绕屏幕物理锚点（如鼠标悬停处）执行滚轮缩放（保持锚点下方图像像素不漂移）
    pub fn zoom_around(&mut self, wheel_steps: i32, anchor: PhysicalPoint) -> bool {
        if wheel_steps == 0 {
            return false;
        }
        let old_size = self.current_size();
        let step = if self.scale_percent < 100 { 10 } else { 15 };
        let delta = wheel_steps * step;
        let next_scale = (self.scale_percent as i32 + delta)
            .clamp(PIN_MIN_SCALE_PCT as i32, PIN_MAX_SCALE_PCT as i32) as u32;
        if next_scale == self.scale_percent {
            return false;
        }

        let rel_x = (anchor.x - self.origin.x) as f64 / f64::from(old_size.width.max(1));
        let rel_y = (anchor.y - self.origin.y) as f64 / f64::from(old_size.height.max(1));

        self.scale_percent = next_scale;
        let new_size = self.current_size();
        self.origin.x = anchor.x - (rel_x * f64::from(new_size.width)).round() as i32;
        self.origin.y = anchor.y - (rel_y * f64::from(new_size.height)).round() as i32;
        true
    }

    /// 重置为 100% 原始尺寸（以当前中心点为基准）
    pub fn reset_scale_100(&mut self) -> bool {
        let center = PhysicalPoint::new(
            self.origin.x + (self.current_size().width as i32) / 2,
            self.origin.y + (self.current_size().height as i32) / 2,
        );
        if self.scale_percent == 100 {
            return false;
        }
        self.scale_percent = 100;
        let sz = self.current_size();
        self.origin.x = center.x - (sz.width as i32) / 2;
        self.origin.y = center.y - (sz.height as i32) / 2;
        true
    }

    /// `Ctrl + 滚轮` 调节不透明度（步进 5%，钳位 20%..=100%）
    pub fn adjust_opacity(&mut self, wheel_steps: i32) -> bool {
        let next = (i32::from(self.opacity_percent) + wheel_steps * 5)
            .clamp(i32::from(PIN_MIN_OPACITY_PCT), i32::from(PIN_MAX_OPACITY_PCT))
            as u8;
        if next != self.opacity_percent {
            self.opacity_percent = next;
            true
        } else {
            false
        }
    }

    /// 直接设定不透明度百分比
    pub fn set_opacity(&mut self, pct: u8) -> bool {
        let clamped = pct.clamp(PIN_MIN_OPACITY_PCT, PIN_MAX_OPACITY_PCT);
        if clamped != self.opacity_percent {
            self.opacity_percent = clamped;
            true
        } else {
            false
        }
    }

    /// 换算为 Win32 SetLayeredWindowAttributes 所需的 0..=255 Alpha 字节
    pub fn layered_alpha_u8(self) -> u8 {
        ((u32::from(self.opacity_percent) * 255 + 50) / 100).clamp(51, 255) as u8
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn zoom_and_opacity_clamp_within_safe_limits() {
        let mut pin = PinTransformState::new(
            PhysicalPoint::new(100, 100),
            PhysicalSize::new(200, 100),
        );
        assert_eq!(pin.current_size(), PhysicalSize::new(200, 100));

        assert!(pin.zoom_around(100, PhysicalPoint::new(200, 150)));
        assert_eq!(pin.scale_percent, PIN_MAX_SCALE_PCT);
        assert_eq!(pin.current_size(), PhysicalSize::new(1000, 500));

        assert!(pin.zoom_around(-200, PhysicalPoint::new(200, 150)));
        assert_eq!(pin.scale_percent, PIN_MIN_SCALE_PCT);

        assert!(pin.adjust_opacity(-100));
        assert_eq!(pin.opacity_percent, PIN_MIN_OPACITY_PCT);
        assert!(pin.layered_alpha_u8() >= 51);
    }
}
