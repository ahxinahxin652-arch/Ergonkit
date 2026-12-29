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
    pub text_disabled: ColorRgba,
    pub popup_bg: ColorRgba,
    pub popup_border: ColorRgba,
    pub segment_track_bg: ColorRgba,
    pub scrollbar_track: ColorRgba,
    pub scrollbar_thumb: ColorRgba,
    pub scrollbar_thumb_hover: ColorRgba,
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
                ColorRgba::from_rgb_u8(28, 29, 34, 1.0)
            },
            sidebar_bg: if mica_active {
                ColorRgba::from_rgb_u8(24, 24, 28, 0.72)
            } else {
                ColorRgba::from_rgb_u8(22, 23, 27, 1.0)
            },
            content_bg: if mica_active {
                ColorRgba::from_rgb_u8(32, 33, 38, 0.78)
            } else {
                ColorRgba::from_rgb_u8(30, 31, 36, 1.0)
            },
            divider: ColorRgba::from_rgb_u8(255, 255, 255, 0.09),
            card_bg: if mica_active {
                ColorRgba::from_rgb_u8(46, 47, 54, 0.86)
            } else {
                ColorRgba::from_rgb_u8(41, 42, 49, 1.0)
            },
            card_border: ColorRgba::from_rgb_u8(255, 255, 255, 0.10),
            nav_selected_bg: ColorRgba::from_rgb_u8(76, 194, 255, 0.18),
            nav_hover_bg: ColorRgba::from_rgb_u8(255, 255, 255, 0.065),
            control_bg: ColorRgba::from_rgb_u8(56, 58, 66, 0.95),
            control_hover: ColorRgba::from_rgb_u8(69, 71, 82, 1.0),
            control_border: ColorRgba::from_rgb_u8(255, 255, 255, 0.14),
            accent: ColorRgba::from_rgb_u8(76, 194, 255, 1.0),
            accent_hover: ColorRgba::from_rgb_u8(102, 206, 255, 1.0),
            accent_text: ColorRgba::from_rgb_u8(12, 18, 24, 1.0),
            text_primary: ColorRgba::from_rgb_u8(246, 247, 250, 1.0),
            text_secondary: ColorRgba::from_rgb_u8(184, 189, 202, 1.0),
            text_disabled: ColorRgba::from_rgb_u8(168, 174, 188, 0.42),
            popup_bg: ColorRgba::from_rgb_u8(46, 48, 56, 1.0),
            popup_border: ColorRgba::from_rgb_u8(255, 255, 255, 0.16),
            segment_track_bg: ColorRgba::from_rgb_u8(30, 31, 37, 1.0),
            scrollbar_track: ColorRgba::from_rgb_u8(255, 255, 255, 0.05),
            scrollbar_thumb: ColorRgba::from_rgb_u8(255, 255, 255, 0.24),
            scrollbar_thumb_hover: ColorRgba::from_rgb_u8(255, 255, 255, 0.44),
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
                ColorRgba::from_rgb_u8(232, 242, 253, 1.0)
            },
            sidebar_bg: if mica_active {
                ColorRgba::from_rgb_u8(222, 236, 252, 0.65)
            } else {
                ColorRgba::from_rgb_u8(222, 236, 252, 1.0)
            },
            content_bg: if mica_active {
                ColorRgba::from_rgb_u8(236, 244, 253, 0.72)
            } else {
                ColorRgba::from_rgb_u8(236, 244, 253, 1.0)
            },
            divider: ColorRgba::from_rgb_u8(24, 106, 190, 0.18),
            card_bg: if mica_active {
                ColorRgba::from_rgb_u8(246, 250, 255, 0.88)
            } else {
                ColorRgba::from_rgb_u8(245, 250, 255, 1.0)
            },
            card_border: ColorRgba::from_rgb_u8(26, 112, 198, 0.24),
            nav_selected_bg: ColorRgba::from_rgb_u8(16, 118, 214, 0.22),
            nav_hover_bg: ColorRgba::from_rgb_u8(16, 118, 214, 0.11),
            control_bg: ColorRgba::from_rgb_u8(226, 239, 253, 1.0),
            control_hover: ColorRgba::from_rgb_u8(204, 227, 251, 1.0),
            control_border: ColorRgba::from_rgb_u8(24, 110, 196, 0.34),
            accent: ColorRgba::from_rgb_u8(12, 110, 206, 1.0),
            accent_hover: ColorRgba::from_rgb_u8(30, 128, 224, 1.0),
            accent_text: ColorRgba::from_rgb_u8(255, 255, 255, 1.0),
            text_primary: ColorRgba::from_rgb_u8(18, 36, 58, 1.0),
            text_secondary: ColorRgba::from_rgb_u8(66, 98, 134, 1.0),
            text_disabled: ColorRgba::from_rgb_u8(84, 114, 146, 0.46),
            popup_bg: ColorRgba::from_rgb_u8(243, 249, 255, 1.0),
            popup_border: ColorRgba::from_rgb_u8(24, 110, 196, 0.30),
            segment_track_bg: ColorRgba::from_rgb_u8(218, 234, 251, 1.0),
            scrollbar_track: ColorRgba::from_rgb_u8(16, 114, 208, 0.09),
            scrollbar_thumb: ColorRgba::from_rgb_u8(16, 114, 208, 0.34),
            scrollbar_thumb_hover: ColorRgba::from_rgb_u8(16, 114, 208, 0.54),
            badge_bg: ColorRgba::from_rgb_u8(16, 116, 212, 0.22),
            status_ok: ColorRgba::from_rgb_u8(15, 123, 15, 1.0),
            status_warn: ColorRgba::from_rgb_u8(157, 93, 0, 1.0),
            status_error: ColorRgba::from_rgb_u8(196, 43, 28, 1.0),
        }
    }
}
