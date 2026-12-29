//! 纯原生 Fluent 2 Direct2D 微控件集合
//!
//! @description 提供导航栏、圆角设置卡片、滑动开关、按钮、快捷键捕获框、共享标注工具栏、诊断指标卡与命中测试区域，完全零 unsafe
//! @author Ahxin
//! @date 2026-12-29

pub mod toolbar;

pub use toolbar::{paint_annotation_toolbar, pixel_to_rgba};

use ergonkit_core::common::{DipPoint, DipRect};
use ergonkit_platform::graphics::{Canvas2D, ColorRgba, FontWeight, TextAlign, TextStyle};

use crate::theme::FluentTheme;

/// 交互控件命中测试矩形条目
///
/// @description 渲染每帧同步登记可点击区域，实现零状态不一致的精确命中判定
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy)]
pub struct HitRegion<Id: Copy> {
    pub id: Id,
    pub rect: DipRect,
}

impl<Id: Copy> HitRegion<Id> {
    pub const fn new(id: Id, rect: DipRect) -> Self {
        Self { id, rect }
    }
}

/// 在命中表里从顶到底查找鼠标命中的交互元素
pub fn hit_test<Id: Copy>(regions: &[HitRegion<Id>], pt: DipPoint) -> Option<Id> {
    regions
        .iter()
        .rev()
        .find(|r| r.rect.contains(pt))
        .map(|r| r.id)
}

/// 绘制左侧导航项（含 Fluent 左侧选中强调竖条）
pub fn draw_nav_item(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    selected: bool,
    hovered: bool,
) {
    if selected {
        canvas.fill_rounded_rect(rect, 6.0, theme.nav_selected_bg);
        let pill = DipRect::from_xywh(rect.left + 3.0, rect.top + 9.0, 3.0, rect.height() - 18.0);
        canvas.fill_rounded_rect(pill, 1.5, theme.accent);
    } else if hovered {
        canvas.fill_rounded_rect(rect, 6.0, theme.nav_hover_bg);
    }

    let text_rect = DipRect::new(rect.left + 16.0, rect.top, rect.right - 10.0, rect.bottom);
    canvas.draw_text(
        label,
        text_rect,
        TextStyle {
            size_dip: 14.0,
            weight: if selected {
                FontWeight::SemiBold
            } else {
                FontWeight::Regular
            },
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );
}

/// 绘制页面顶部主标题与副标题
pub fn draw_page_header(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    title: &str,
    subtitle: &str,
) {
    let title_rect = DipRect::from_xywh(rect.left, rect.top, rect.width(), 32.0);
    canvas.draw_text(
        title,
        title_rect,
        TextStyle {
            size_dip: 22.0,
            weight: FontWeight::Bold,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );

    let sub_rect = DipRect::from_xywh(rect.left, rect.top + 32.0, rect.width(), 20.0);
    canvas.draw_text(
        subtitle,
        sub_rect,
        TextStyle {
            size_dip: 12.5,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_secondary,
        },
    );
}

/// 绘制标准 Fluent 圆角设置卡片（默认右侧预留 170 DIP 控件区）
pub fn draw_setting_card(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    title: &str,
    description: &str,
) {
    draw_setting_card_with_reserve(canvas, theme, rect, title, description, 170.0);
}

/// 绘制支持自定义右侧预留宽度的 Fluent 圆角设置卡片（避免多按钮组遮挡左侧说明文字）
pub fn draw_setting_card_with_reserve(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    title: &str,
    description: &str,
    right_reserve_dip: f32,
) {
    canvas.fill_rounded_rect(rect, 8.0, theme.card_bg);
    canvas.stroke_rounded_rect(rect, 8.0, theme.card_border, 1.0);

    let text_right = (rect.right - right_reserve_dip).max(rect.left + 120.0);
    let title_rect = DipRect::new(rect.left + 16.0, rect.top + 11.0, text_right, rect.top + 31.0);
    canvas.draw_text(
        title,
        title_rect,
        TextStyle {
            size_dip: 14.0,
            weight: FontWeight::SemiBold,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );

    let desc_rect = DipRect::new(
        rect.left + 16.0,
        rect.top + 33.0,
        text_right,
        rect.bottom - 8.0,
    );
    canvas.draw_text(
        description,
        desc_rect,
        TextStyle {
            size_dip: 12.0,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: false,
            wrap: true,
            color: theme.text_secondary,
        },
    );
}

/// 绘制 Fluent 2 滑动开关（推荐 42×22 DIP）
pub fn draw_toggle_switch(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    checked: bool,
    hovered: bool,
) {
    let radius = rect.height() * 0.5;
    if checked {
        let bg = if hovered { theme.accent_hover } else { theme.accent };
        canvas.fill_rounded_rect(rect, radius, bg);
        let knob_r = (rect.height() - 8.0) * 0.5;
        canvas.fill_circle(
            rect.right - radius,
            rect.top + radius,
            knob_r,
            theme.accent_text,
        );
    } else {
        let bg = if hovered {
            theme.control_hover
        } else {
            theme.control_bg
        };
        canvas.fill_rounded_rect(rect, radius, bg);
        canvas.stroke_rounded_rect(rect, radius, theme.control_border, 1.2);
        let knob_r = (rect.height() - 8.0) * 0.5;
        canvas.fill_circle(
            rect.left + radius,
            rect.top + radius,
            knob_r,
            theme.text_secondary,
        );
    }
}

/// 绘制 Fluent 圆角按钮（支持主强调按钮与次级标准按钮）
pub fn draw_button(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    primary: bool,
    hovered: bool,
) {
    if primary {
        let bg = if hovered { theme.accent_hover } else { theme.accent };
        canvas.fill_rounded_rect(rect, 6.0, bg);
        canvas.draw_text(
            label,
            rect,
            TextStyle {
                size_dip: 13.0,
                weight: FontWeight::SemiBold,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: theme.accent_text,
            },
        );
    } else {
        let bg = if hovered {
            theme.control_hover
        } else {
            theme.control_bg
        };
        canvas.fill_rounded_rect(rect, 6.0, bg);
        canvas.stroke_rounded_rect(rect, 6.0, theme.control_border, 1.0);
        canvas.draw_text(
            label,
            rect,
            TextStyle {
                size_dip: 13.0,
                weight: FontWeight::Regular,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );
    }
}

/// 绘制紧凑状态/快捷键胶囊标签
pub fn draw_badge(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    accent: bool,
) {
    let bg = if accent {
        theme.badge_bg
    } else {
        theme.control_bg
    };
    let fg = if accent {
        theme.accent
    } else {
        theme.text_secondary
    };
    canvas.fill_rounded_rect(rect, 6.0, bg);
    canvas.stroke_rounded_rect(rect, 6.0, theme.card_border, 1.0);
    canvas.draw_text(
        label,
        rect,
        TextStyle {
            size_dip: 12.0,
            weight: FontWeight::SemiBold,
            align: TextAlign::Center,
            vcenter: true,
            wrap: false,
            color: fg,
        },
    );
}

/// 绘制交互式快捷键录制框（点击进入录制态，高亮强调边框等待按键捕获）
///
/// @description 常规态展示当前已绑定快捷键，录制态切换主题高亮框并提示按下新快捷键
/// @author Ahxin
/// @date 2026-12-29
pub fn draw_hotkey_recorder(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    recording: bool,
    hovered: bool,
) {
    if recording {
        canvas.fill_rounded_rect(rect, 6.0, theme.badge_bg);
        canvas.stroke_rounded_rect(rect, 6.0, theme.accent, 1.8);
        canvas.draw_text(
            "请按快捷键... (Esc取消)",
            rect.inset(6.0, 0.0),
            TextStyle {
                size_dip: 12.0,
                weight: FontWeight::SemiBold,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: theme.accent,
            },
        );
    } else {
        let bg = if hovered {
            theme.control_hover
        } else {
            theme.control_bg
        };
        let border = if hovered {
            theme.accent
        } else {
            theme.control_border
        };
        canvas.fill_rounded_rect(rect, 6.0, bg);
        canvas.stroke_rounded_rect(rect, 6.0, border, 1.0);
        canvas.draw_text(
            label,
            rect.inset(6.0, 0.0),
            TextStyle {
                size_dip: 12.5,
                weight: FontWeight::SemiBold,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );
    }
}

/// 绘制诊断页健康指标卡片（指标名 + 醒目主值 + 辅助说明 + 左上角状态点）
pub fn draw_metric_card(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    title: &str,
    value: &str,
    subtext: &str,
    status_color: ColorRgba,
) {
    canvas.fill_rounded_rect(rect, 8.0, theme.card_bg);
    canvas.stroke_rounded_rect(rect, 8.0, theme.card_border, 1.0);

    canvas.fill_circle(rect.left + 16.0, rect.top + 19.0, 4.0, status_color);

    let title_rect = DipRect::new(rect.left + 26.0, rect.top + 10.0, rect.right - 12.0, rect.top + 28.0);
    canvas.draw_text(
        title,
        title_rect,
        TextStyle {
            size_dip: 12.0,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_secondary,
        },
    );

    let val_rect = DipRect::new(rect.left + 14.0, rect.top + 32.0, rect.right - 12.0, rect.top + 60.0);
    canvas.draw_text(
        value,
        val_rect,
        TextStyle {
            size_dip: 19.0,
            weight: FontWeight::Bold,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );

    let sub_rect = DipRect::new(
        rect.left + 14.0,
        rect.top + 62.0,
        rect.right - 12.0,
        rect.bottom - 8.0,
    );
    canvas.draw_text(
        subtext,
        sub_rect,
        TextStyle {
            size_dip: 11.5,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_secondary,
        },
    );
}
