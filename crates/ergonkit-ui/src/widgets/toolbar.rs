//! 截图与桌面贴图共享 Snipaste 风格纯图标 Direct2D 工具栏绘制器
//!
//! @description 面向安全 Canvas2D 接口绘制紧凑暗色 Fluent 纯矢量图标工具栏（零位图内存、全 DPI 锐利抗锯齿）、
//!              粗细/6色调色子栏与多语言悬浮说明气泡，由全屏截图遮罩与贴图独立悬浮工具栏 100% 共享复用
//! @author Ahxin
//! @date 2026-12-29

use ergonkit_core::common::DipRect;
use ergonkit_core::screenshot::{AnnotationTool, PixelRgb, ToolbarAction, ToolbarLayout};
use ergonkit_platform::graphics::{Canvas2D, ColorRgba, FontWeight, TextAlign, TextStyle};

/// 将纯领域 RGB 色值转换为 Direct2D 线性 sRGBA 颜色
pub fn pixel_to_rgba(rgb: PixelRgb, alpha: f32) -> ColorRgba {
    ColorRgba::from_rgb_u8(rgb.r, rgb.g, rgb.b, alpha)
}

/// 在任意 `Canvas2D`（截图遮罩偏移画布或独立分层浮窗画布）上绘制共享纯图标图像处理工具栏与悬浮多语言说明
pub fn paint_annotation_toolbar(
    canvas: &mut dyn Canvas2D,
    layout: &ToolbarLayout,
    hovered: Option<ToolbarAction>,
    tooltip_text: Option<&str>,
) {
    let s = layout.scale;
    let bg_dark = ColorRgba::from_rgb_u8(24, 26, 32, 0.96);
    let outer_shadow = ColorRgba::from_rgb_u8(0, 0, 0, 0.50);
    let border_col = ColorRgba::from_rgb_u8(255, 255, 255, 0.18);
    let top_highlight = ColorRgba::from_rgb_u8(255, 255, 255, 0.24);

    // 1. 主工具栏胶囊底座（双层立体描边：外暗边防白底融边 + 内微亮边 + 顶部细微逆光）
    canvas.fill_rounded_rect(layout.main_bar_local, 7.0 * s, bg_dark);
    canvas.stroke_rounded_rect(
        layout.main_bar_local.inset(-0.6 * s, -0.6 * s),
        7.4 * s,
        outer_shadow,
        1.0 * s,
    );
    canvas.stroke_rounded_rect(layout.main_bar_local, 7.0 * s, border_col, 1.0 * s);
    canvas.draw_line(
        layout.main_bar_local.left + 7.0 * s,
        layout.main_bar_local.top + 0.8 * s,
        layout.main_bar_local.right - 7.0 * s,
        layout.main_bar_local.top + 0.8 * s,
        top_highlight,
        1.0 * s,
    );

    // 2. 子调色/粗细栏胶囊底座（仅激活标注工具时存在）
    if let Some(sub_rect) = layout.sub_bar_local {
        canvas.fill_rounded_rect(sub_rect, 6.0 * s, bg_dark);
        canvas.stroke_rounded_rect(
            sub_rect.inset(-0.6 * s, -0.6 * s),
            6.4 * s,
            outer_shadow,
            1.0 * s,
        );
        canvas.stroke_rounded_rect(sub_rect, 6.0 * s, border_col, 1.0 * s);
    }

    // 3. 分组分隔竖线
    let sep_col = ColorRgba::from_rgb_u8(255, 255, 255, 0.16);
    for sep in &layout.separators {
        canvas.draw_line(sep.x, sep.y0, sep.x, sep.y1, sep_col, 1.0 * s);
    }

    // 4. 全部纯矢量图标按钮
    for btn in &layout.buttons {
        draw_icon_button(
            canvas,
            btn.rect,
            btn.action,
            s,
            btn.selected,
            btn.primary,
            btn.enabled,
            btn.enabled && hovered == Some(btn.action),
        );
    }

    // 5. 连续大小选择滑块（比例预览点 + 进度轨 + 圆形滑柄 + 数值读数，支持拖拽与左右键微调）
    if let Some(slider) = layout.size_slider.as_ref() {
        let is_active = matches!(hovered, Some(ToolbarAction::SelectThickness(_)));

        // 实时比例预览圆点（同步显示当前所选颜色与相对粗细）
        canvas.fill_circle(
            slider.preview_dot_center.x,
            slider.preview_dot_center.y,
            slider.preview_dot_radius + 0.8 * s,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.25),
        );
        canvas.fill_circle(
            slider.preview_dot_center.x,
            slider.preview_dot_center.y,
            slider.preview_dot_radius,
            pixel_to_rgba(slider.preview_color, 1.0),
        );

        // 滑块轨道底槽与左侧高亮进度条
        let track_r = (slider.track_rect.height() * 0.5).max(1.0);
        canvas.fill_rounded_rect(
            slider.track_rect,
            track_r,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.18),
        );
        let filled = DipRect::new(
            slider.track_rect.left,
            slider.track_rect.top,
            slider.thumb_center.x.max(slider.track_rect.left),
            slider.track_rect.bottom,
        );
        if filled.width() > 0.5 {
            canvas.fill_rounded_rect(
                filled,
                track_r,
                ColorRgba::from_rgb_u8(76, 194, 255, 0.96),
            );
        }

        // 圆形滑柄（悬停/拖拽时外圈柔和光晕反馈）
        if is_active {
            canvas.fill_circle(
                slider.thumb_center.x,
                slider.thumb_center.y,
                slider.thumb_radius + 2.8 * s,
                ColorRgba::from_rgb_u8(76, 194, 255, 0.28),
            );
        }
        canvas.fill_circle(
            slider.thumb_center.x,
            slider.thumb_center.y,
            slider.thumb_radius + 0.8 * s,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.95),
        );
        canvas.fill_circle(
            slider.thumb_center.x,
            slider.thumb_center.y,
            slider.thumb_radius - 0.6 * s,
            ColorRgba::from_rgb_u8(248, 250, 254, 1.0),
        );

        // 紧凑实时数值读数（文字显示字号、马赛克显示半径、画笔/形状显示线宽）
        let val_label = slider.display_value.to_string();
        canvas.draw_text(
            &val_label,
            slider.value_rect,
            TextStyle {
                size_dip: 10.6 * s,
                weight: FontWeight::SemiBold,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(216, 224, 236, 0.96),
            },
        );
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

    // 7. 悬浮多语言说明气泡（仅当悬停在图标上且提供有效译文时在透明提示带内精准绘制）
    if let (Some(act), Some(tip)) = (hovered, tooltip_text) {
        if !tip.is_empty() {
            if let Some(btn) = layout.buttons.iter().find(|b| b.action == act) {
                let target_cx = (btn.rect.left + btn.rect.right) * 0.5;
                draw_hover_tooltip(canvas, layout, target_cx, tip);
            }
        }
    }
}

fn draw_hover_tooltip(
    canvas: &mut dyn Canvas2D,
    layout: &ToolbarLayout,
    target_cx: f32,
    text: &str,
) {
    let s = layout.scale;
    let band = layout.tooltip_band_local;
    let est_text_w = estimate_tooltip_text_width(text, s);
    let max_w = layout.main_bar_local.width().max(48.0 * s);
    let pill_w = (est_text_w + 16.0 * s).clamp(38.0 * s, max_w);
    let min_left = layout.main_bar_local.left;
    let max_left = (layout.main_bar_local.right - pill_w).max(min_left);
    let pill_left = (target_cx - pill_w * 0.5).clamp(min_left, max_left);
    let pill_rect = DipRect::new(pill_left, band.top, pill_left + pill_w, band.bottom);

    canvas.fill_rounded_rect(
        pill_rect,
        5.0 * s,
        ColorRgba::from_rgb_u8(18, 20, 26, 0.96),
    );
    canvas.stroke_rounded_rect(
        pill_rect,
        5.0 * s,
        ColorRgba::from_rgb_u8(255, 255, 255, 0.18),
        1.0 * s,
    );
    canvas.draw_text(
        text,
        pill_rect.inset(4.0 * s, 0.0),
        TextStyle {
            size_dip: 11.0 * s,
            weight: FontWeight::Regular,
            align: TextAlign::Center,
            vcenter: true,
            wrap: false,
            color: ColorRgba::from_rgb_u8(242, 245, 250, 1.0),
        },
    );
}

/// 估算多语种（ASCII + CJK / 假名 / 韩文）提示文本像素宽度，避免固定宽度截断或过宽
fn estimate_tooltip_text_width(text: &str, scale: f32) -> f32 {
    let mut width = 0.0f32;
    for ch in text.chars() {
        if ch.is_ascii() {
            width += if matches!(ch, 'i' | 'l' | 'I' | ' ' | '.' | ':' | '(' | ')') {
                4.2
            } else {
                6.6
            };
        } else {
            width += 11.4;
        }
    }
    width * scale
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_button(
    canvas: &mut dyn Canvas2D,
    rect: DipRect,
    action: ToolbarAction,
    scale: f32,
    selected: bool,
    primary: bool,
    enabled: bool,
    hovered: bool,
) {
    if selected {
        canvas.fill_rounded_rect(
            rect,
            5.0 * scale,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.24),
        );
        canvas.stroke_rounded_rect(
            rect,
            5.0 * scale,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.78),
            1.0 * scale,
        );
    } else if hovered {
        let hover_bg = if matches!(action, ToolbarAction::Cancel) {
            ColorRgba::from_rgb_u8(232, 69, 69, 0.28)
        } else if primary {
            ColorRgba::from_rgb_u8(52, 199, 89, 0.26)
        } else {
            ColorRgba::from_rgb_u8(255, 255, 255, 0.12)
        };
        canvas.fill_rounded_rect(rect, 5.0 * scale, hover_bg);
    }

    let fg = if !enabled {
        ColorRgba::from_rgb_u8(126, 130, 142, 0.45)
    } else if selected {
        ColorRgba::from_rgb_u8(102, 210, 255, 1.0)
    } else if primary {
        if hovered {
            ColorRgba::from_rgb_u8(94, 224, 128, 1.0)
        } else {
            ColorRgba::from_rgb_u8(72, 210, 108, 1.0)
        }
    } else if matches!(action, ToolbarAction::Cancel) && hovered {
        ColorRgba::from_rgb_u8(255, 118, 124, 1.0)
    } else {
        ColorRgba::from_rgb_u8(238, 241, 246, 0.96)
    };

    let cx = (rect.left + rect.right) * 0.5;
    let cy = (rect.top + rect.bottom) * 0.5;
    draw_action_vector_icon(canvas, action, cx, cy, scale, fg);
}

/// 纯 Direct2D 矢量图标库（参考 Snipaste 工具栏视觉语言，零位图占用、任意 DPI 锐利）
fn draw_action_vector_icon(
    canvas: &mut dyn Canvas2D,
    action: ToolbarAction,
    cx: f32,
    cy: f32,
    s: f32,
    fg: ColorRgba,
) {
    let sw = 1.5 * s;
    match action {
        ToolbarAction::SelectTool(AnnotationTool::Rect) => {
            let r = DipRect::from_xywh(cx - 6.5 * s, cy - 4.8 * s, 13.0 * s, 9.6 * s);
            canvas.stroke_rounded_rect(r, 1.2 * s, fg, sw);
        }
        ToolbarAction::SelectTool(AnnotationTool::Ellipse) => {
            let r = DipRect::from_xywh(cx - 6.8 * s, cy - 5.0 * s, 13.6 * s, 10.0 * s);
            canvas.stroke_ellipse(r, fg, sw);
        }
        ToolbarAction::SelectTool(AnnotationTool::Arrow) => {
            // Snipaste 风格左下 → 右上对角箭头
            let x0 = cx - 5.2 * s;
            let y0 = cy + 5.2 * s;
            let x1 = cx + 5.0 * s;
            let y1 = cy - 5.0 * s;
            canvas.draw_line(x0, y0, x1, y1, fg, 1.6 * s);
            canvas.draw_line(x1, y1, x1 - 4.8 * s, y1, fg, 1.6 * s);
            canvas.draw_line(x1, y1, x1, y1 + 4.8 * s, fg, 1.6 * s);
        }
        ToolbarAction::SelectTool(AnnotationTool::Freehand) => {
            // Snipaste 风格对角铅笔（笔尖 + 笔身双边 + 笔尾橡皮帽）
            let tip_x = cx - 5.4 * s;
            let tip_y = cy + 5.4 * s;
            let a_x = cx - 4.0 * s;
            let a_y = cy + 1.6 * s;
            let b_x = cx - 1.6 * s;
            let b_y = cy + 4.0 * s;
            let c_x = cx + 2.4 * s;
            let c_y = cy - 4.8 * s;
            let d_x = cx + 4.8 * s;
            let d_y = cy - 2.4 * s;
            canvas.draw_line(tip_x, tip_y, a_x, a_y, fg, 1.35 * s);
            canvas.draw_line(tip_x, tip_y, b_x, b_y, fg, 1.35 * s);
            canvas.draw_line(a_x, a_y, c_x, c_y, fg, 1.35 * s);
            canvas.draw_line(b_x, b_y, d_x, d_y, fg, 1.35 * s);
            canvas.draw_line(c_x, c_y, d_x, d_y, fg, 1.35 * s);
            // 笔尾金属箍线
            canvas.draw_line(
                cx + 0.8 * s,
                cy - 3.2 * s,
                cx + 3.2 * s,
                cy - 0.8 * s,
                fg,
                1.25 * s,
            );
        }
        ToolbarAction::SelectTool(AnnotationTool::Mosaic) => {
            // Snipaste 标志性 3×3 棋盘格马赛克图标
            let cell = 3.8 * s;
            let start_x = cx - cell * 1.5;
            let start_y = cy - cell * 1.5;
            let mid = ColorRgba::new(fg.r, fg.g, fg.b, fg.a * 0.42);
            let light = ColorRgba::new(fg.r, fg.g, fg.b, fg.a * 0.16);
            for row in 0..3 {
                for col in 0..3 {
                    let color = match (row, col) {
                        (0, 0) | (0, 2) | (2, 0) | (2, 2) => fg,
                        (1, 1) => ColorRgba::new(fg.r, fg.g, fg.b, fg.a * 0.88),
                        (0, 1) | (2, 1) => mid,
                        _ => light,
                    };
                    let r = DipRect::from_xywh(
                        start_x + col as f32 * cell,
                        start_y + row as f32 * cell,
                        cell - 0.3 * s,
                        cell - 0.3 * s,
                    );
                    canvas.fill_rounded_rect(r, 0.4 * s, color);
                }
            }
        }
        ToolbarAction::SelectTool(AnnotationTool::StepBadge) => {
            // 带数字 1 的圆环序号标注图标
            let ring = DipRect::from_xywh(cx - 6.2 * s, cy - 6.2 * s, 12.4 * s, 12.4 * s);
            canvas.stroke_ellipse(ring, fg, 1.35 * s);
            canvas.draw_text(
                "1",
                ring,
                TextStyle {
                    size_dip: 9.2 * s,
                    weight: FontWeight::Bold,
                    align: TextAlign::Center,
                    vcenter: true,
                    wrap: false,
                    color: fg,
                },
            );
        }
        ToolbarAction::SelectTool(AnnotationTool::Text) => {
            // Snipaste 风格衬线粗体 T 图标
            let top_y = cy - 5.0 * s;
            let bot_y = cy + 5.2 * s;
            canvas.draw_line(cx - 5.0 * s, top_y, cx + 5.0 * s, top_y, fg, 1.85 * s);
            canvas.draw_line(cx - 5.0 * s, top_y, cx - 5.0 * s, top_y + 1.8 * s, fg, 1.4 * s);
            canvas.draw_line(cx + 5.0 * s, top_y, cx + 5.0 * s, top_y + 1.8 * s, fg, 1.4 * s);
            canvas.draw_line(cx, top_y, cx, bot_y, fg, 1.85 * s);
            canvas.draw_line(cx - 2.6 * s, bot_y, cx + 2.6 * s, bot_y, fg, 1.45 * s);
        }
        ToolbarAction::Undo => {
            draw_undo_redo_icon(canvas, cx, cy, s, fg, -1.0);
        }
        ToolbarAction::Redo => {
            draw_undo_redo_icon(canvas, cx, cy, s, fg, 1.0);
        }
        ToolbarAction::Cancel => {
            // 清晰关闭/取消 × 图标
            let d = 4.6 * s;
            canvas.draw_line(cx - d, cy - d, cx + d, cy + d, fg, 1.8 * s);
            canvas.draw_line(cx + d, cy - d, cx - d, cy + d, fg, 1.8 * s);
        }
        ToolbarAction::PinSelection => {
            // Snipaste 风格倾斜大头针/图钉图标
            canvas.draw_line(
                cx - 5.6 * s,
                cy + 5.6 * s,
                cx - 1.4 * s,
                cy + 1.4 * s,
                fg,
                1.5 * s,
            );
            // 图钉托盘横杠
            canvas.draw_line(
                cx - 3.6 * s,
                cy - 0.8 * s,
                cx + 0.8 * s,
                cy + 3.6 * s,
                fg,
                1.75 * s,
            );
            // 钉身双侧
            canvas.draw_line(
                cx - 1.8 * s,
                cy - 0.6 * s,
                cx + 1.5 * s,
                cy - 3.9 * s,
                fg,
                1.45 * s,
            );
            canvas.draw_line(
                cx + 0.6 * s,
                cy + 1.8 * s,
                cx + 3.9 * s,
                cy - 1.5 * s,
                fg,
                1.45 * s,
            );
            // 顶部钉帽
            canvas.draw_line(
                cx + 0.6 * s,
                cy - 4.7 * s,
                cx + 4.7 * s,
                cy - 0.6 * s,
                fg,
                1.95 * s,
            );
        }
        ToolbarAction::SavePng => {
            // Snipaste 风格经典软盘保存图标
            let outer = DipRect::from_xywh(cx - 5.8 * s, cy - 5.8 * s, 11.6 * s, 11.6 * s);
            canvas.stroke_rounded_rect(outer, 1.3 * s, fg, 1.45 * s);
            // 顶部金属滑盖区
            let shutter = DipRect::from_xywh(cx - 3.0 * s, cy - 5.6 * s, 6.0 * s, 4.0 * s);
            canvas.stroke_rounded_rect(shutter, 0.5 * s, fg, 1.2 * s);
            // 底部标签盒
            let label = DipRect::from_xywh(cx - 3.6 * s, cy + 1.2 * s, 7.2 * s, 4.4 * s);
            canvas.stroke_rounded_rect(label, 0.6 * s, fg, 1.2 * s);
        }
        ToolbarAction::CopyImage => {
            // Snipaste 风格双页叠加复制图标
            let back_l = cx - 5.2 * s;
            let back_t = cy - 5.6 * s;
            let back_r = cx + 2.0 * s;
            let back_b = cy + 2.6 * s;
            canvas.draw_line(back_l, back_t, back_r, back_t, fg, 1.35 * s);
            canvas.draw_line(back_l, back_t, back_l, back_b, fg, 1.35 * s);
            canvas.draw_line(back_r, back_t, back_r, cy - 3.2 * s, fg, 1.35 * s);
            canvas.draw_line(back_l, back_b, cx - 2.6 * s, back_b, fg, 1.35 * s);

            let front = DipRect::from_xywh(cx - 2.2 * s, cy - 2.8 * s, 7.6 * s, 8.8 * s);
            canvas.stroke_rounded_rect(front, 1.0 * s, fg, 1.45 * s);
        }
        ToolbarAction::Finish => {
            // 醒目对勾 ✓ 完成图标
            canvas.draw_line(
                cx - 5.2 * s,
                cy + 0.4 * s,
                cx - 1.4 * s,
                cy + 4.4 * s,
                fg,
                2.0 * s,
            );
            canvas.draw_line(
                cx - 1.4 * s,
                cy + 4.4 * s,
                cx + 5.4 * s,
                cy - 4.2 * s,
                fg,
                2.0 * s,
            );
        }
        ToolbarAction::SelectColor(_) | ToolbarAction::SelectThickness(_) => {}
    }
}

/// 镜像绘制撤销（dir = -1.0）与重做（dir = 1.0）弧形回退箭头
fn draw_undo_redo_icon(
    canvas: &mut dyn Canvas2D,
    cx: f32,
    cy: f32,
    s: f32,
    fg: ColorRgba,
    dir: f32,
) {
    let tip_x = cx + dir * 5.0 * s;
    let tip_y = cy - 2.0 * s;
    // 箭头两翼
    canvas.draw_line(tip_x, tip_y, tip_x - dir * 3.4 * s, tip_y - 3.0 * s, fg, 1.55 * s);
    canvas.draw_line(tip_x, tip_y, tip_x - dir * 3.4 * s, tip_y + 3.0 * s, fg, 1.55 * s);
    // 水平顶段 + 折弯回弧
    let bend_x = cx - dir * 2.2 * s;
    let outer_x = cx - dir * 4.8 * s;
    let mid_y = cy + 0.2 * s;
    let low_y = cy + 2.6 * s;
    let bot_y = cy + 4.6 * s;
    canvas.draw_line(tip_x, tip_y, bend_x, tip_y, fg, 1.55 * s);
    canvas.draw_line(bend_x, tip_y, outer_x, mid_y, fg, 1.55 * s);
    canvas.draw_line(outer_x, mid_y, outer_x, low_y, fg, 1.55 * s);
    canvas.draw_line(outer_x, low_y, bend_x, bot_y, fg, 1.55 * s);
    canvas.draw_line(bend_x, bot_y, cx + dir * 1.4 * s, bot_y, fg, 1.55 * s);
}
