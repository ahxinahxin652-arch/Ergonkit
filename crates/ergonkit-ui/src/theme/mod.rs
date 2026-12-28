//! Fluent 2 主题配色引擎（自动跟随系统浅色/深色与 Win11 Mica 降级）
//!
//! @description 统一提供深/浅色卡片、文字、强调色、状态色与 Mica 透明策略；动效时长统一读取 ergonkit_core::motion::MotionConfig
//! @author Ahxin
//! @date 2026-12-28

use ergonkit_core::motion::MotionConfig;
use ergonkit_platform::graphics::ColorRgba;

/// Fluent 2 界面配色与动效主题
///
/// @description 支持 Win11 Mica 透视半透明卡片以及 Win10 1903+ 现代纯色柔和降级
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy)]
pub struct FluentTheme {
    pub is_dark: bool,
    pub mica_active: bool,
    pub motion: MotionConfig,
    pub window_clear: ColorRgba,
    pub sidebar_bg: ColorRgba,
    pub content_bg: ColorRgba,
    pub divider: ColorRgba,
    pub card_bg: ColorRgba,
    pub card_border: ColorRgba,
    pub nav_selected_bg: ColorRgba,
    pub nav_hover_bg: ColorRgba,
    pub control_bg: ColorRgba,
    pub control_hover: ColorRgba,
    pub control_border: ColorRgba,
    pub accent: ColorRgba,
    pub accent_hover: ColorRgba,
    pub accent_text: ColorRgba,
    pub text_primary: ColorRgba,
    pub text_secondary: ColorRgba,
    pub badge_bg: ColorRgba,
    pub status_ok: ColorRgba,
    pub status_warn: ColorRgba,
    pub status_error: ColorRgba,
}

impl FluentTheme {
    /// 按当前系统深浅色与 Mica 可用性生成对应配色方案
    pub fn resolve(is_dark: bool, mica_active: bool) -> Self {
        if is_dark {
            Self::dark(mica_active)
        } else {
            Self::light(mica_active)
        }
    }

    pub fn dark(mica_active: bool) -> Self {
        Self {
            is_dark: true,
            mica_active,
            motion: MotionConfig::DEFAULT,
            window_clear: if mica_active {
                ColorRgba::TRANSPARENT
            } else {
                ColorRgba::from_rgb_u8(32, 32, 36, 1.0)
            },
            sidebar_bg: if mica_active {
                ColorRgba::from_rgb_u8(24, 24, 28, 0.32)
            } else {
                ColorRgba::from_rgb_u8(26, 26, 30, 1.0)
            },
            content_bg: if mica_active {
                ColorRgba::from_rgb_u8(34, 34, 38, 0.42)
            } else {
                ColorRgba::from_rgb_u8(32, 32, 36, 1.0)
            },
            divider: ColorRgba::from_rgb_u8(255, 255, 255, 0.08),
            card_bg: if mica_active {
                ColorRgba::from_rgb_u8(46, 46, 52, 0.72)
            } else {
                ColorRgba::from_rgb_u8(43, 43, 48, 1.0)
            },
            card_border: ColorRgba::from_rgb_u8(255, 255, 255, 0.09),
            nav_selected_bg: ColorRgba::from_rgb_u8(255, 255, 255, 0.08),
            nav_hover_bg: ColorRgba::from_rgb_u8(255, 255, 255, 0.045),
            control_bg: ColorRgba::from_rgb_u8(58, 58, 66, 0.85),
            control_hover: ColorRgba::from_rgb_u8(70, 70, 78, 0.92),
            control_border: ColorRgba::from_rgb_u8(255, 255, 255, 0.12),
            accent: ColorRgba::from_rgb_u8(76, 194, 255, 1.0),
            accent_hover: ColorRgba::from_rgb_u8(102, 206, 255, 1.0),
            accent_text: ColorRgba::from_rgb_u8(12, 18, 24, 1.0),
            text_primary: ColorRgba::from_rgb_u8(245, 246, 248, 1.0),
            text_secondary: ColorRgba::from_rgb_u8(170, 174, 184, 1.0),
            badge_bg: ColorRgba::from_rgb_u8(76, 194, 255, 0.16),
            status_ok: ColorRgba::from_rgb_u8(108, 203, 95, 1.0),
            status_warn: ColorRgba::from_rgb_u8(252, 211, 77, 1.0),
            status_error: ColorRgba::from_rgb_u8(255, 138, 148, 1.0),
        }
    }

    pub fn light(mica_active: bool) -> Self {
        Self {
            is_dark: false,
            mica_active,
            motion: MotionConfig::DEFAULT,
            window_clear: if mica_active {
                ColorRgba::TRANSPARENT
            } else {
                ColorRgba::from_rgb_u8(243, 245, 248, 1.0)
            },
            sidebar_bg: if mica_active {
                ColorRgba::from_rgb_u8(242, 244, 248, 0.42)
            } else {
                ColorRgba::from_rgb_u8(236, 239, 244, 1.0)
            },
            content_bg: if mica_active {
                ColorRgba::from_rgb_u8(249, 250, 252, 0.56)
            } else {
                ColorRgba::from_rgb_u8(245, 247, 250, 1.0)
            },
            divider: ColorRgba::from_rgb_u8(0, 0, 0, 0.08),
            card_bg: if mica_active {
                ColorRgba::from_rgb_u8(255, 255, 255, 0.80)
            } else {
                ColorRgba::from_rgb_u8(255, 255, 255, 1.0)
            },
            card_border: ColorRgba::from_rgb_u8(0, 0, 0, 0.08),
            nav_selected_bg: ColorRgba::from_rgb_u8(0, 0, 0, 0.06),
            nav_hover_bg: ColorRgba::from_rgb_u8(0, 0, 0, 0.035),
            control_bg: ColorRgba::from_rgb_u8(248, 249, 251, 0.95),
            control_hover: ColorRgba::from_rgb_u8(238, 241, 246, 1.0),
            control_border: ColorRgba::from_rgb_u8(0, 0, 0, 0.12),
            accent: ColorRgba::from_rgb_u8(0, 103, 192, 1.0),
            accent_hover: ColorRgba::from_rgb_u8(20, 118, 204, 1.0),
            accent_text: ColorRgba::from_rgb_u8(255, 255, 255, 1.0),
            text_primary: ColorRgba::from_rgb_u8(24, 26, 32, 1.0),
            text_secondary: ColorRgba::from_rgb_u8(94, 98, 110, 1.0),
            badge_bg: ColorRgba::from_rgb_u8(0, 103, 192, 0.11),
            status_ok: ColorRgba::from_rgb_u8(15, 123, 15, 1.0),
            status_warn: ColorRgba::from_rgb_u8(157, 93, 0, 1.0),
            status_error: ColorRgba::from_rgb_u8(196, 43, 28, 1.0),
        }
    }
}
