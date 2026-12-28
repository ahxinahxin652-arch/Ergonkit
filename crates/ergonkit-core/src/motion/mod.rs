//! 全局统一动效规范子域
//!
//! @description 定义全应用浮层、控件与过渡动画的统一时长与缓动曲线常量，确保干脆利落、无拖影、不卡顿
//! @author Ahxin
//! @date 2026-12-28

/// 全局统一动效时长与缓动规范
///
/// @description 所有设置页控件、截图工具栏、手势尾迹淡出与悬浮条必须统一读取本常量，禁止随意硬编码长动画
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionConfig {
    /// 浮层与手势尾迹淡入/淡出时长（毫秒）
    pub overlay_fade_ms: u32,
    /// 开关/按钮按压与状态回弹时长（毫秒）
    pub control_press_ms: u32,
    /// 设置页左侧标签页内容切换时长（毫秒）
    pub tab_switch_ms: u32,
}

impl MotionConfig {
    /// 默认干脆利落 Fluent 动效配置
    pub const DEFAULT: Self = Self {
        overlay_fade_ms: 90,
        control_press_ms: 120,
        tab_switch_ms: 140,
    };

    /// 标准减速缓出曲线（FastOutSlowIn 近似三次缓出），输入 `t ∈ [0.0, 1.0]`
    pub fn ease_out_cubic(t: f32) -> f32 {
        let clamped = t.clamp(0.0, 1.0);
        let inv = 1.0 - clamped;
        1.0 - inv * inv * inv
    }

    /// 按经过毫秒数与目标时长计算缓出进度 `[0.0, 1.0]`
    pub fn progress(elapsed_ms: u32, duration_ms: u32) -> f32 {
        if duration_ms == 0 {
            return 1.0;
        }
        Self::ease_out_cubic(elapsed_ms as f32 / duration_ms as f32)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn motion_progress_clamps_and_eases_monotonically() {
        assert_eq!(MotionConfig::progress(0, 120), 0.0);
        assert_eq!(MotionConfig::progress(120, 120), 1.0);
        assert_eq!(MotionConfig::progress(999, 120), 1.0);
        assert_eq!(MotionConfig::progress(10, 0), 1.0);
        let p_mid = MotionConfig::progress(60, 120);
        assert!(p_mid > 0.5 && p_mid < 1.0);
    }
}
