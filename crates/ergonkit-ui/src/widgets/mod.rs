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

/// 绘制左侧导航项（纯粹淡蓝柔和胶囊选中态，无左侧竖条；支持未开放功能禁用灰态）
pub fn draw_nav_item(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    selected: bool,
    hovered: bool,
    disabled: bool,
) {
    if !disabled {
        if selected {
            canvas.fill_rounded_rect(rect, 6.0, theme.nav_selected_bg);
        } else if hovered {
            canvas.fill_rounded_rect(rect, 6.0, theme.nav_hover_bg);
        }
    }

    let text_rect = DipRect::new(rect.left + 12.0, rect.top, rect.right - 8.0, rect.bottom);
    canvas.draw_text(
        label,
        text_rect,
        TextStyle {
            size_dip: 13.0,
            weight: if selected && !disabled {
                FontWeight::SemiBold
            } else {
                FontWeight::Regular
            },
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: if disabled {
                theme.text_disabled
            } else if selected {
                theme.accent
            } else {
                theme.text_primary
            },
        },
    );
}

/// 绘制简洁单行页面主标题（去除冗余灰色副标题，紧凑清晰）
pub fn draw_compact_page_title(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    title: &str,
) {
    canvas.draw_text(
        title,
        rect,
        TextStyle {
            size_dip: 18.0,
            weight: FontWeight::Bold,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );
}

/// 绘制紧凑单行 Fluent 圆角设置卡片（仅保留主标题，彻底去除灰色说明文字）
pub fn draw_compact_setting_card(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    title: &str,
    right_reserve_dip: f32,
) {
    canvas.fill_rounded_rect(rect, 8.0, theme.card_bg);
    canvas.stroke_rounded_rect(rect, 8.0, theme.card_border, 1.0);

    let text_right = (rect.right - right_reserve_dip).max(rect.left + 72.0);
    let title_rect = DipRect::new(rect.left + 14.0, rect.top, text_right, rect.bottom);
    canvas.draw_text(
        title,
        title_rect,
        TextStyle {
            size_dip: 13.5,
            weight: FontWeight::SemiBold,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );
}

/// 绘制带矢量外部链接图标的链接按钮（供 GitHub 仓库入口等使用，零位图额外内存开销）
///
/// @description 矢量绘制标准 Fluent 外链方框与右上箭头图标，任意 DPI 缩放均锐利无锯齿
/// @author Ahxin
/// @date 2026-12-29
pub fn draw_link_button(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    hovered: bool,
) {
    let bg = if hovered {
        theme.badge_bg
    } else {
        theme.control_bg
    };
    let border = if hovered {
        theme.accent
    } else {
        theme.control_border
    };
    let fg = if hovered {
        theme.accent
    } else {
        theme.text_primary
    };
    let icon_color = theme.accent;

    canvas.fill_rounded_rect(rect, 6.0, bg);
    canvas.stroke_rounded_rect(rect, 6.0, border, 1.0);

    let icon_size = 9.0;
    let icon_x = if label.is_empty() {
        (rect.left + rect.right - icon_size) * 0.5
    } else {
        let text_rect = DipRect::new(rect.left + 9.0, rect.top, rect.right - 22.0, rect.bottom);
        canvas.draw_text(
            label,
            text_rect,
            TextStyle {
                size_dip: 12.0,
                weight: FontWeight::SemiBold,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: fg,
            },
        );
        rect.right - 19.0
    };
    let icon_y = (rect.top + rect.bottom - icon_size) * 0.5;
    draw_external_link_icon(canvas, icon_x, icon_y, icon_size, icon_color);
}

/// 矢量绘制 9×9 DIP 外部链接图标（缺口方框 + 右上箭头）
fn draw_external_link_icon(
    canvas: &mut dyn Canvas2D,
    x: f32,
    y: f32,
    size: f32,
    color: ColorRgba,
) {
    let stroke = 1.35;
    let l = x;
    let t = y + 1.0;
    let r = x + size - 1.0;
    let b = y + size;
    // 左侧与底部及部分顶/右边框
    canvas.draw_line(l, t, l + size * 0.45, t, color, stroke);
    canvas.draw_line(l, t, l, b, color, stroke);
    canvas.draw_line(l, b, r, b, color, stroke);
    canvas.draw_line(r, b, r, y + size * 0.55, color, stroke);
    // 右上角外链箭头
    let ax = x + size;
    let ay = y;
    canvas.draw_line(x + size * 0.44, y + size * 0.56, ax, ay, color, stroke);
    canvas.draw_line(ax - 3.6, ay, ax, ay, color, stroke);
    canvas.draw_line(ax, ay, ax, ay + 3.6, color, stroke);
}

/// 绘制 Fluent 2 分段选择控件（经典多选一胶囊条，供外观主题「跟随系统 / 浅色 / 深色」一键切换）
///
/// @description 内部零额外分配，直接依据外部传入的段落矩形渲染圆角底槽、选中强调胶囊与悬停高亮
/// @author Ahxin
/// @date 2026-12-29
pub fn draw_segmented_control(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    track_rect: DipRect,
    item_rects: &[DipRect],
    labels: &[&str],
    selected_idx: usize,
    hovered_idx: Option<usize>,
) {
    canvas.fill_rounded_rect(track_rect, 6.0, theme.segment_track_bg);
    canvas.stroke_rounded_rect(track_rect, 6.0, theme.control_border, 1.0);

    for (idx, (&rect, &label)) in item_rects.iter().zip(labels.iter()).enumerate() {
        let is_selected = idx == selected_idx;
        let is_hovered = hovered_idx == Some(idx);

        if is_selected {
            let bg = if is_hovered {
                theme.accent_hover
            } else {
                theme.accent
            };
            canvas.fill_rounded_rect(rect, 4.5, bg);
            canvas.draw_text(
                label,
                rect,
                TextStyle {
                    size_dip: 11.5,
                    weight: FontWeight::SemiBold,
                    align: TextAlign::Center,
                    vcenter: true,
                    wrap: false,
                    color: theme.accent_text,
                },
            );
        } else {
            if is_hovered {
                canvas.fill_rounded_rect(rect, 4.5, theme.nav_hover_bg);
            }
            canvas.draw_text(
                label,
                rect,
                TextStyle {
                    size_dip: 11.5,
                    weight: FontWeight::Regular,
                    align: TextAlign::Center,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_primary,
                },
            );
        }
    }
}

/// 绘制 Fluent 2 下拉选择框触发器（内置抗锯齿矢量倒三角/正三角指示器）
///
/// @description 与 draw_dropdown_popup 配套实现纯 Direct2D 下拉选择器，零额外 HWND 与系统句柄占用
/// @author Ahxin
/// @date 2026-12-29
pub fn draw_dropdown_trigger(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    label: &str,
    open: bool,
    hovered: bool,
) {
    let bg = if open || hovered {
        theme.control_hover
    } else {
        theme.control_bg
    };
    let border = if open || hovered {
        theme.accent
    } else {
        theme.control_border
    };
    canvas.fill_rounded_rect(rect, 6.0, bg);
    canvas.stroke_rounded_rect(rect, 6.0, border, if open { 1.4 } else { 1.0 });

    let text_rect = DipRect::new(rect.left + 10.0, rect.top, rect.right - 24.0, rect.bottom);
    canvas.draw_text(
        label,
        text_rect,
        TextStyle {
            size_dip: 12.5,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );

    let cx = rect.right - 13.0;
    let cy = (rect.top + rect.bottom) * 0.5;
    let color = if open { theme.accent } else { theme.text_secondary };
    if open {
        canvas.draw_line(cx - 3.5, cy + 1.5, cx, cy - 2.0, color, 1.4);
        canvas.draw_line(cx, cy - 2.0, cx + 3.5, cy + 1.5, color, 1.4);
    } else {
        canvas.draw_line(cx - 3.5, cy - 1.5, cx, cy + 2.0, color, 1.4);
        canvas.draw_line(cx, cy + 2.0, cx + 3.5, cy - 1.5, color, 1.4);
    }
}

/// 纯几何下拉菜单弹出定位模型（自动检测底部越界并向上翻转，保证 500×500 紧凑窗口内永不被裁切）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropdownMenuLayout {
    pub menu_rect: DipRect,
    pub item_height: f32,
    pub padding: f32,
    pub count: usize,
    pub flipped_up: bool,
}

impl DropdownMenuLayout {
    pub const ITEM_HEIGHT: f32 = 28.0;
    pub const PADDING: f32 = 4.0;
    pub const GAP: f32 = 4.0;

    /// 按触发器位置与视口高度计算弹出菜单矩形
    pub fn compute(trigger: DipRect, viewport_h: f32, count: usize) -> Self {
        let menu_h = (count as f32) * Self::ITEM_HEIGHT + Self::PADDING * 2.0;
        let down_top = trigger.bottom + Self::GAP;
        let fits_down = down_top + menu_h <= viewport_h - 8.0;
        let up_top = (trigger.top - Self::GAP - menu_h).max(8.0);
        let (top, flipped_up) = if fits_down {
            (down_top, false)
        } else {
            (up_top, true)
        };
        Self {
            menu_rect: DipRect::from_xywh(trigger.left, top, trigger.width(), menu_h),
            item_height: Self::ITEM_HEIGHT,
            padding: Self::PADDING,
            count,
            flipped_up,
        }
    }

    /// 返回第 index 项菜单选项的精确矩形
    pub fn item_rect(&self, index: usize) -> DipRect {
        let y = self.menu_rect.top + self.padding + (index as f32) * self.item_height;
        DipRect::from_xywh(
            self.menu_rect.left + self.padding,
            y,
            (self.menu_rect.width() - self.padding * 2.0).max(16.0),
            self.item_height,
        )
    }
}

/// 绘制纯 Direct2D Fluent 2 浮动下拉菜单面板
pub fn draw_dropdown_popup(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    layout: &DropdownMenuLayout,
    labels: &[&str],
    selected_idx: usize,
    hovered_idx: Option<usize>,
) {
    // 柔和外阴影层
    let shadow = DipRect::new(
        layout.menu_rect.left - 1.0,
        layout.menu_rect.top + 2.0,
        layout.menu_rect.right + 1.0,
        layout.menu_rect.bottom + 3.0,
    );
    let shadow_color = if theme.is_dark {
        ColorRgba::new(0.0, 0.0, 0.0, 0.36)
    } else {
        ColorRgba::new(0.0, 0.0, 0.0, 0.12)
    };
    canvas.fill_rounded_rect(shadow, 8.0, shadow_color);
    canvas.fill_rounded_rect(layout.menu_rect, 7.0, theme.popup_bg);
    canvas.stroke_rounded_rect(layout.menu_rect, 7.0, theme.popup_border, 1.0);

    for (idx, label) in labels.iter().enumerate() {
        let item_r = layout.item_rect(idx);
        let is_selected = idx == selected_idx;
        let is_hovered = hovered_idx == Some(idx);

        if is_selected {
            canvas.fill_rounded_rect(item_r, 5.0, theme.nav_selected_bg);
        } else if is_hovered {
            canvas.fill_rounded_rect(item_r, 5.0, theme.nav_hover_bg);
        }

        canvas.draw_text(
            label,
            DipRect::new(item_r.left + 10.0, item_r.top, item_r.right - 8.0, item_r.bottom),
            TextStyle {
                size_dip: 12.5,
                weight: if is_selected {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Regular
                },
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: if is_selected {
                    theme.accent
                } else {
                    theme.text_primary
                },
            },
        );
    }
}

/// 垂直滚动条动态几何计算模型（内容未超出视口时严格返回 None，绝不出现伪滚动）
///
/// @description 依据真实内容总高度与视口高度精确计算最大滚动量、滑块高度、位置与拖拽反映射
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollBarMetrics {
    pub max_scroll: f32,
    pub track_rect: DipRect,
    pub thumb_rect: DipRect,
}

impl ScrollBarMetrics {
    /// 当 `content_h > viewport_h + 0.5` 时返回垂直滚动条几何参数，否则返回 `None`
    pub fn compute(
        content_right: f32,
        viewport_h: f32,
        content_h: f32,
        scroll_y: f32,
    ) -> Option<Self> {
        let max_scroll = content_h - viewport_h;
        if max_scroll <= 0.5 || viewport_h <= 24.0 {
            return None;
        }
        let clamped_y = scroll_y.clamp(0.0, max_scroll);
        let track_top = 8.0;
        let track_bottom = (viewport_h - 8.0).max(track_top + 28.0);
        let track_h = track_bottom - track_top;
        let thumb_h = ((viewport_h / content_h) * track_h).clamp(28.0, track_h);
        let travel = (track_h - thumb_h).max(0.0);
        let ratio = clamped_y / max_scroll;
        let thumb_top = track_top + ratio * travel;

        let track_rect = DipRect::new(
            (content_right - 12.0).max(0.0),
            track_top,
            (content_right - 2.0).max(4.0),
            track_bottom,
        );
        let thumb_rect = DipRect::new(
            (content_right - 8.5).max(0.0),
            thumb_top,
            (content_right - 3.5).max(4.0),
            thumb_top + thumb_h,
        );
        Some(Self {
            max_scroll,
            track_rect,
            thumb_rect,
        })
    }

    /// 将拖拽得到的期望滑块顶部 Y 坐标精确反映射为 `[0.0, max_scroll]` 滚动偏移
    pub fn scroll_y_for_thumb_top(&self, desired_thumb_top: f32) -> f32 {
        let travel = (self.track_rect.height() - self.thumb_rect.height()).max(0.0);
        if travel <= 0.01 {
            return 0.0;
        }
        let ratio = ((desired_thumb_top - self.track_rect.top) / travel).clamp(0.0, 1.0);
        ratio * self.max_scroll
    }
}

/// 绘制极简 Fluent 2 垂直圆角滚动条（仅在内容超出视口时显示）
pub fn draw_vertical_scrollbar(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    metrics: &ScrollBarMetrics,
    hovered: bool,
    dragging: bool,
) {
    let active = hovered || dragging;
    if active {
        let visual_track = DipRect::new(
            metrics.thumb_rect.left - 1.5,
            metrics.track_rect.top,
            metrics.thumb_rect.right + 1.0,
            metrics.track_rect.bottom,
        );
        canvas.fill_rounded_rect(visual_track, 4.0, theme.scrollbar_track);
    }

    let thumb = if active {
        DipRect::new(
            metrics.thumb_rect.left - 0.8,
            metrics.thumb_rect.top,
            metrics.thumb_rect.right + 0.5,
            metrics.thumb_rect.bottom,
        )
    } else {
        metrics.thumb_rect
    };
    let color = if active {
        theme.scrollbar_thumb_hover
    } else {
        theme.scrollbar_thumb
    };
    canvas.fill_rounded_rect(thumb, thumb.width() * 0.5, color);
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
        rect.inset(3.0, 0.0),
        TextStyle {
            size_dip: 11.5,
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
    recording_placeholder: &str,
    recording: bool,
    hovered: bool,
) {
    if recording {
        canvas.fill_rounded_rect(rect, 6.0, theme.badge_bg);
        canvas.stroke_rounded_rect(rect, 6.0, theme.accent, 1.8);
        canvas.draw_text(
            recording_placeholder,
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

/// 绘制紧凑版诊断指标卡片（适配 500×500 紧凑窗口 2 列栅格，保留关键调试数值）
pub fn draw_compact_metric_card(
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

    canvas.fill_circle(rect.left + 13.0, rect.top + 15.0, 3.5, status_color);

    let title_rect = DipRect::new(rect.left + 22.0, rect.top + 6.0, rect.right - 10.0, rect.top + 24.0);
    canvas.draw_text(
        title,
        title_rect,
        TextStyle {
            size_dip: 11.5,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_secondary,
        },
    );

    let val_rect = DipRect::new(rect.left + 12.0, rect.top + 24.0, rect.right - 10.0, rect.top + 48.0);
    canvas.draw_text(
        value,
        val_rect,
        TextStyle {
            size_dip: 16.5,
            weight: FontWeight::Bold,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_primary,
        },
    );

    let sub_rect = DipRect::new(
        rect.left + 12.0,
        rect.top + 49.0,
        rect.right - 10.0,
        rect.bottom - 6.0,
    );
    canvas.draw_text(
        subtext,
        sub_rect,
        TextStyle {
            size_dip: 11.0,
            weight: FontWeight::Regular,
            align: TextAlign::Leading,
            vcenter: true,
            wrap: false,
            color: theme.text_secondary,
        },
    );
}

/// 纯矢量紧凑功能微图标类型（22×22 DIP 零位图占用，任意 DPI 锐利且跨 5 语种零文字溢出）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicroIcon {
    Folder,
    Rename,
    Clear,
    Delete,
    Check,
    Cancel,
}

/// 微图标按钮视觉语义色调（替代多余布尔参数，调用点更直观清晰）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicroIconTone {
    Neutral,
    Primary,
    Destructive,
}

/// 绘制轻量圆角矢量微图标按钮（适配 500×500 紧凑设置窗行内操作）
pub fn draw_micro_icon_button(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    icon: MicroIcon,
    hovered: bool,
    disabled: bool,
    tone: MicroIconTone,
) {
    if tone == MicroIconTone::Primary {
        let bg = if disabled {
            theme.control_bg
        } else if hovered {
            theme.accent_hover
        } else {
            theme.accent
        };
        canvas.fill_rounded_rect(rect, 5.0, bg);
    } else if !disabled && hovered {
        let bg = if tone == MicroIconTone::Destructive {
            ColorRgba::new(theme.status_error.r, theme.status_error.g, theme.status_error.b, 0.14)
        } else {
            theme.control_hover
        };
        canvas.fill_rounded_rect(rect, 5.0, bg);
    }

    let color = if disabled {
        theme.text_disabled
    } else if tone == MicroIconTone::Primary {
        theme.accent_text
    } else if tone == MicroIconTone::Destructive && hovered {
        theme.status_error
    } else if hovered {
        theme.accent
    } else {
        theme.text_secondary
    };

    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    let stroke = 1.3;

    match icon {
        MicroIcon::Folder => {
            let body = DipRect::from_xywh(cx - 5.5, cy - 3.0, 11.0, 7.5);
            canvas.stroke_rounded_rect(body, 1.5, color, stroke);
            canvas.draw_line(cx - 5.5, cy - 3.0, cx - 5.5, cy - 4.8, color, stroke);
            canvas.draw_line(cx - 5.5, cy - 4.8, cx - 1.2, cy - 4.8, color, stroke);
            canvas.draw_line(cx - 1.2, cy - 4.8, cx + 0.2, cy - 3.0, color, stroke);
        }
        MicroIcon::Rename => {
            // 极简斜向铅笔 + 底部基线
            canvas.draw_line(cx - 4.0, cy + 3.5, cx + 3.2, cy - 3.7, color, stroke);
            canvas.draw_line(cx - 1.6, cy + 4.4, cx + 4.4, cy - 1.6, color, stroke);
            canvas.draw_line(cx + 3.2, cy - 3.7, cx + 4.4, cy - 1.6, color, stroke);
            canvas.draw_line(cx - 4.5, cy + 4.5, cx - 4.0, cy + 3.5, color, stroke);
            canvas.draw_line(cx - 4.5, cy + 4.5, cx - 1.6, cy + 4.4, color, stroke);
        }
        MicroIcon::Clear => {
            // 极简清空垃圾桶轮廓
            canvas.draw_line(cx - 4.8, cy - 3.5, cx + 4.8, cy - 3.5, color, stroke);
            canvas.draw_line(cx - 1.8, cy - 5.0, cx + 1.8, cy - 5.0, color, stroke);
            let bin = DipRect::from_xywh(cx - 3.8, cy - 3.5, 7.6, 8.2);
            canvas.stroke_rounded_rect(bin, 1.2, color, stroke);
            canvas.draw_line(cx - 1.3, cy - 1.2, cx - 1.3, cy + 2.8, color, 1.1);
            canvas.draw_line(cx + 1.3, cy - 1.2, cx + 1.3, cy + 2.8, color, 1.1);
        }
        MicroIcon::Delete | MicroIcon::Cancel => {
            let r = 3.6;
            canvas.draw_line(cx - r, cy - r, cx + r, cy + r, color, stroke);
            canvas.draw_line(cx + r, cy - r, cx - r, cy + r, color, stroke);
        }
        MicroIcon::Check => {
            canvas.draw_line(cx - 4.2, cy + 0.2, cx - 1.1, cy + 3.4, color, 1.5);
            canvas.draw_line(cx - 1.1, cy + 3.4, cx + 4.6, cy - 3.2, color, 1.5);
        }
    }
}

/// 绘制 Fluent 2 单选圆点（供当前激活贴图分组行使用）
pub fn draw_radio_dot(canvas: &mut dyn Canvas2D, theme: &FluentTheme, cx: f32, cy: f32, selected: bool) {
    let outer = DipRect::new(cx - 6.0, cy - 6.0, cx + 6.0, cy + 6.0);
    let border = if selected {
        theme.accent
    } else {
        theme.control_border
    };
    canvas.stroke_ellipse(outer, border, if selected { 1.5 } else { 1.2 });
    if selected {
        canvas.fill_circle(cx, cy, 3.2, theme.accent);
    }
}

/// 绘制纯原生 Direct2D 内联文本输入框（零子 HWND，支持中英文 IME 输入与自动省略裁剪防溢出）
pub fn draw_inline_text_input(
    canvas: &mut dyn Canvas2D,
    theme: &FluentTheme,
    rect: DipRect,
    value: &str,
    placeholder: &str,
    focused: bool,
) {
    let bg = if focused {
        theme.card_bg
    } else {
        theme.control_bg
    };
    let border = if focused {
        theme.accent
    } else {
        theme.control_border
    };
    canvas.fill_rounded_rect(rect, 6.0, bg);
    canvas.stroke_rounded_rect(rect, 6.0, border, if focused { 1.5 } else { 1.0 });

    let inner = DipRect::new(rect.left + 8.0, rect.top, rect.right - 8.0, rect.bottom);
    if value.is_empty() {
        canvas.draw_text(
            placeholder,
            inner,
            TextStyle {
                size_dip: 12.0,
                weight: FontWeight::Regular,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_secondary,
            },
        );
    } else {
        // 输入超宽时自动滚动显示末尾内容与光标，既保证实时可见刚键入字符又严格不溢出输入框
        let avail_w = inner.width().max(24.0);
        let max_est = (avail_w - 8.0).max(16.0);
        let mut tail_chars: Vec<char> = Vec::new();
        let mut acc_w = 0.0f32;
        for ch in value.chars().rev() {
            let cw = if ch.is_ascii() { 7.4 } else { 12.8 };
            if acc_w + cw > max_est && !tail_chars.is_empty() {
                break;
            }
            acc_w += cw;
            tail_chars.push(ch);
        }
        tail_chars.reverse();
        let visible: String = tail_chars.into_iter().collect();
        let display = if focused {
            format!("{visible}|")
        } else {
            visible
        };
        canvas.draw_text(
            &display,
            inner,
            TextStyle {
                size_dip: 12.5,
                weight: FontWeight::Regular,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_is_hidden_when_content_fits_viewport() {
        assert!(ScrollBarMetrics::compute(480.0, 460.0, 340.0, 0.0).is_none());
        assert!(ScrollBarMetrics::compute(480.0, 460.0, 460.0, 0.0).is_none());
        assert!(ScrollBarMetrics::compute(480.0, 460.0, 460.4, 0.0).is_none());
    }

    #[test]
    fn scrollbar_computes_bounds_and_roundtrips_drag_mapping() {
        let m_top = ScrollBarMetrics::compute(480.0, 400.0, 800.0, 0.0).unwrap();
        assert!((m_top.max_scroll - 400.0).abs() < 0.01);
        assert!((m_top.thumb_rect.top - m_top.track_rect.top).abs() < 0.01);
        assert!((m_top.scroll_y_for_thumb_top(m_top.track_rect.top) - 0.0).abs() < 0.01);

        let m_mid = ScrollBarMetrics::compute(480.0, 400.0, 800.0, 200.0).unwrap();
        let recovered = m_mid.scroll_y_for_thumb_top(m_mid.thumb_rect.top);
        assert!((recovered - 200.0).abs() < 0.5);

        let m_bot = ScrollBarMetrics::compute(480.0, 400.0, 800.0, 999.0).unwrap();
        assert!((m_bot.thumb_rect.bottom - m_bot.track_rect.bottom).abs() < 0.01);
        assert!((m_bot.scroll_y_for_thumb_top(m_bot.thumb_rect.top) - 400.0).abs() < 0.5);
    }

    #[test]
    fn dropdown_flips_upward_when_near_bottom_edge() {
        let near_top = DipRect::from_xywh(300.0, 120.0, 110.0, 28.0);
        let down = DropdownMenuLayout::compute(near_top, 460.0, 3);
        assert!(!down.flipped_up);
        assert!(down.menu_rect.top > near_top.bottom);

        let near_bottom = DipRect::from_xywh(300.0, 410.0, 110.0, 28.0);
        let up = DropdownMenuLayout::compute(near_bottom, 460.0, 3);
        assert!(up.flipped_up);
        assert!(up.menu_rect.bottom < near_bottom.top);
    }
}
