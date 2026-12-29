//! 截图与桌面贴图共享 Direct2D 图像处理工具栏绘制器
//!
//! @description 面向安全 Canvas2D 接口绘制紧凑暗色 Fluent 标注工具栏与粗细/6色调色子栏，
//!              由全屏截图遮罩与贴图独立悬浮工具栏 100% 共享复用，零 unsafe
//! @author Ahxin
//! @date 2026-12-29

use ergonkit_core::common::DipRect;
use ergonkit_core::screenshot::{PixelRgb, ToolbarAction, ToolbarLayout};
use ergonkit_platform::graphics::{Canvas2D, ColorRgba, FontWeight, TextAlign, TextStyle};

/// 将纯领域 RGB 色值转换为 Direct2D 线性 sRGBA 颜色
pub fn pixel_to_rgba(rgb: PixelRgb, alpha: f32) -> ColorRgba {
    ColorRgba::from_rgb_u8(rgb.r, rgb.g, rgb.b, alpha)
}

/// 在任意 `Canvas2D`（截图遮罩偏移画布或独立分层浮窗画布）上绘制共享图像处理工具栏
pub fn paint_annotation_toolbar(
    canvas: &mut dyn Canvas2D,
    layout: &ToolbarLayout,
    hovered: Option<ToolbarAction>,
) {
    let s = layout.scale;
    let bg_dark = ColorRgba::from_rgb_u8(26, 28, 33, 0.96);
    let border_col = ColorRgba::from_rgb_u8(255, 255, 255, 0.16);

    // 1. 主工具栏胶囊底座
    canvas.fill_rounded_rect(layout.main_bar_local, 7.0 * s, bg_dark);
    canvas.stroke_rounded_rect(layout.main_bar_local, 7.0 * s, border_col, 1.0 * s);

    // 2. 子调色/粗细栏胶囊底座（仅激活标注工具时存在）
    if let Some(sub_rect) = layout.sub_bar_local {
        canvas.fill_rounded_rect(sub_rect, 6.0 * s, bg_dark);
        canvas.stroke_rounded_rect(sub_rect, 6.0 * s, border_col, 1.0 * s);
    }

    // 3. 分隔竖线
    let sep_col = ColorRgba::from_rgb_u8(255, 255, 255, 0.16);
    for sep in &layout.separators {
        canvas.draw_line(sep.x, sep.y0, sep.x, sep.y1, sep_col, 1.0 * s);
    }

    // 4. 全部工具按钮与右侧动作按钮
    for btn in &layout.buttons {
        draw_bar_button(
            canvas,
            btn.rect,
            btn.label,
            s,
            btn.selected,
            btn.primary,
            btn.enabled,
            btn.enabled && hovered == Some(btn.action),
        );
    }

    // 5. 3 档粗细选择圆点
    for dot in &layout.thickness_dots {
        let act = ToolbarAction::SelectThickness(dot.thickness);
        let is_hovered = hovered == Some(act);
        if dot.selected {
            canvas.fill_rounded_rect(
                dot.hit_rect,
                5.0 * s,
                ColorRgba::from_rgb_u8(76, 194, 255, 0.24),
            );
        } else if is_hovered {
            canvas.fill_rounded_rect(
                dot.hit_rect,
                5.0 * s,
                ColorRgba::from_rgb_u8(255, 255, 255, 0.10),
            );
        }
        let col = if dot.selected {
            ColorRgba::from_rgb_u8(76, 194, 255, 1.0)
        } else {
            ColorRgba::from_rgb_u8(190, 195, 206, 0.92)
        };
        canvas.fill_circle(dot.center.x, dot.center.y, dot.dot_radius, col);
    }

    // 6. 6 色圆点调色板
    for sw in &layout.color_swatches {
        let act = ToolbarAction::SelectColor(sw.index);
        let is_hovered = hovered == Some(act);
        if sw.selected {
            canvas.fill_circle(
                sw.center.x,
                sw.center.y,
                9.5 * s,
                ColorRgba::from_rgb_u8(255, 255, 255, 0.95),
            );
        } else if is_hovered {
            canvas.fill_circle(
                sw.center.x,
                sw.center.y,
                9.0 * s,
                ColorRgba::from_rgb_u8(255, 255, 255, 0.35),
            );
        }
        canvas.fill_circle(
            sw.center.x,
            sw.center.y,
            sw.radius,
            pixel_to_rgba(sw.color, 1.0),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bar_button(
    canvas: &mut dyn Canvas2D,
    rect: DipRect,
    label: &str,
    scale: f32,
    selected: bool,
    primary: bool,
    enabled: bool,
    hovered: bool,
) {
    if primary {
        let bg = if hovered {
            ColorRgba::from_rgb_u8(102, 206, 255, 1.0)
        } else {
            ColorRgba::from_rgb_u8(76, 194, 255, 1.0)
        };
        canvas.fill_rounded_rect(rect, 5.0 * scale, bg);
        canvas.draw_text(
            label,
            rect,
            TextStyle {
                size_dip: 12.0 * scale,
                weight: FontWeight::Bold,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(10, 16, 22, 1.0),
            },
        );
        return;
    }

    if selected {
        canvas.fill_rounded_rect(
            rect,
            5.0 * scale,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.24),
        );
        canvas.stroke_rounded_rect(
            rect,
            5.0 * scale,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.85),
            1.0 * scale,
        );
    } else if hovered {
        canvas.fill_rounded_rect(
            rect,
            5.0 * scale,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.10),
        );
    }

    let text_col = if !enabled {
        ColorRgba::from_rgb_u8(120, 124, 134, 0.55)
    } else if selected {
        ColorRgba::from_rgb_u8(102, 210, 255, 1.0)
    } else {
        ColorRgba::from_rgb_u8(240, 242, 246, 1.0)
    };

    canvas.draw_text(
        label,
        rect,
        TextStyle {
            size_dip: 12.0 * scale,
            weight: if selected {
                FontWeight::SemiBold
            } else {
                FontWeight::Regular
            },
            align: TextAlign::Center,
            vcenter: true,
            wrap: false,
            color: text_col,
        },
    );
}
