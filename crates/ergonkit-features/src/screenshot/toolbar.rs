//! 截图选区紧凑悬浮 Direct2D 标注工具栏
//!
//! @description 自适应所在显示器 PerMonitorV2 DPI 独立缩放，提供 7 类标注工具、6 色调色板、3 档粗细及撤销/重做/贴图/保存/取消/完成操作
//! @author Ahxin
//! @date 2026-12-28

use ergonkit_core::common::{
    dpi_scale, MonitorInfo, PhysicalPoint, PhysicalRect, PhysicalSize, STANDARD_DPI,
};
use ergonkit_core::screenshot::{
    compute_toolbar_rect, AnnotationTool, PixelRgb, StrokeThickness, ANNOTATION_PALETTE,
};
use ergonkit_platform::graphics::{ColorRgba, FontWeight, TextAlign, TextStyle};
use ergonkit_platform::win32::OverlayCanvas;

/// 工具栏可点击动作标识
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    SelectTool(AnnotationTool),
    SelectColor(usize),
    SelectThickness(StrokeThickness),
    Undo,
    Redo,
    PinSelection,
    SavePng,
    Cancel,
    FinishCopy,
}

#[derive(Debug, Clone, Copy)]
struct ToolbarHit {
    action: ToolbarAction,
    rect: PhysicalRect,
}

/// 悬浮标注工具栏视图与命中测试模型
///
/// @description 每帧根据当前选区与所在显示器边界计算防出屏位置并登记物理命中区
/// @author Ahxin
/// @date 2026-12-28
#[derive(Default)]
pub struct AnnotationToolbar {
    bar_bounds: Option<PhysicalRect>,
    sub_bounds: Option<PhysicalRect>,
    hits: Vec<ToolbarHit>,
    hovered: Option<ToolbarAction>,
}

impl AnnotationToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    /// 判断物理坐标是否位于主工具栏或调色子栏内部（防止点击工具栏时误触发重新框选）
    pub fn contains_point(&self, pt: PhysicalPoint) -> bool {
        self.bar_bounds.is_some_and(|r| r.contains(pt))
            || self.sub_bounds.is_some_and(|r| r.contains(pt))
    }

    /// 更新悬停命中状态，返回是否发生视觉变化需要重绘
    pub fn update_hover(&mut self, pt: PhysicalPoint) -> bool {
        let next = self.hit_test(pt);
        if next != self.hovered {
            self.hovered = next;
            true
        } else {
            false
        }
    }

    /// 查询物理坐标命中的工具栏按钮动作
    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<ToolbarAction> {
        self.hits
            .iter()
            .rev()
            .find(|h| h.rect.contains(pt))
            .map(|h| h.action)
    }

    /// 清空隐藏态下的命中表
    pub fn clear_layout(&mut self) {
        self.bar_bounds = None;
        self.sub_bounds = None;
        self.hits.clear();
    }

    /// 渲染主工具栏与调色/粗细子栏（按目标屏幕 DPI 自动等比缩放）
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        canvas: &mut OverlayCanvas<'_>,
        selection: PhysicalRect,
        monitors: &[MonitorInfo],
        active_tool: Option<AnnotationTool>,
        color_index: usize,
        thickness: StrokeThickness,
        can_undo: bool,
        can_redo: bool,
    ) {
        self.hits.clear();
        self.sub_bounds = None;

        let center = PhysicalPoint::new(
            selection.left + selection.width() / 2,
            selection.top + selection.height() / 2,
        );
        let mon = monitors
            .iter()
            .find(|m| m.bounds.contains(center))
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .or_else(|| monitors.first());

        let dpi = mon.map_or(STANDARD_DPI, |m| m.dpi);
        let mon_bounds = mon.map_or(
            PhysicalRect::new(-32768, -32768, 32768, 32768),
            |m| m.bounds,
        );
        let s = dpi_scale(dpi);
        let px = |dip: f32| -> i32 { (dip * s).round() as i32 };

        let pad_x = px(8.0);
        let gap = px(4.0);
        let sep_w = px(10.0);
        let btn_h = px(28.0);
        let bar_h = px(38.0);
        let tool_w = px(44.0);
        let act_w = px(44.0);
        let finish_w = px(58.0);

        // 7 个工具 + 分隔 + (撤销/重做/贴图/保存/取消) 5 个动作 + 完成主按钮
        let total_w = pad_x * 2
            + tool_w * 7
            + gap * 6
            + sep_w
            + act_w * 5
            + gap * 5
            + finish_w;

        let bar_rect = compute_toolbar_rect(
            selection,
            mon_bounds,
            PhysicalSize::new(total_w.max(120) as u32, bar_h.max(28) as u32),
            px(8.0),
        );
        self.bar_bounds = Some(bar_rect);

        let bg_dark = ColorRgba::from_rgb_u8(26, 28, 33, 0.96);
        let border_col = ColorRgba::from_rgb_u8(255, 255, 255, 0.14);
        canvas.fill_rounded_rect(bar_rect, 7.0 * s, bg_dark);
        canvas.stroke_rounded_rect(bar_rect, 7.0 * s, border_col, 1.0 * s);

        let mut cur_x = bar_rect.left + pad_x;
        let btn_y = bar_rect.top + (bar_h - btn_h) / 2;

        // 1. 绘制 7 个标注工具按钮
        for tool in AnnotationTool::ALL {
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + tool_w, btn_y + btn_h);
            let act = ToolbarAction::SelectTool(tool);
            draw_bar_button(
                canvas,
                r,
                tool.short_label(),
                s,
                active_tool == Some(tool),
                false,
                true,
                self.hovered == Some(act),
            );
            self.hits.push(ToolbarHit { action: act, rect: r });
            cur_x += tool_w + gap;
        }

        // 分隔竖线
        let sep_x = cur_x - gap / 2 + sep_w / 2;
        canvas.draw_line(
            PhysicalPoint::new(sep_x, bar_rect.top + px(8.0)),
            PhysicalPoint::new(sep_x, bar_rect.bottom - px(8.0)),
            ColorRgba::from_rgb_u8(255, 255, 255, 0.16),
            1.0 * s,
        );
        cur_x += sep_w - gap;

        // 2. 撤销 / 重做 / 贴图 / 保存 / 取消 / 完成
        let actions: [(ToolbarAction, &str, bool, bool); 6] = [
            (ToolbarAction::Undo, "撤销", can_undo, false),
            (ToolbarAction::Redo, "重做", can_redo, false),
            (ToolbarAction::PinSelection, "贴图", true, false),
            (ToolbarAction::SavePng, "保存", true, false),
            (ToolbarAction::Cancel, "取消", true, false),
            (ToolbarAction::FinishCopy, "完成", true, true),
        ];

        for (act, label, enabled, is_primary) in actions {
            let w = if is_primary { finish_w } else { act_w };
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + w, btn_y + btn_h);
            draw_bar_button(
                canvas,
                r,
                label,
                s,
                false,
                is_primary,
                enabled,
                enabled && self.hovered == Some(act),
            );
            if enabled {
                self.hits.push(ToolbarHit { action: act, rect: r });
            }
            cur_x += w + gap;
        }

        // 3. 若当前激活了任意标注工具，展示紧凑粗细 + 6 色调色子栏
        if active_tool.is_some() {
            let sub_h = px(32.0);
            let sub_w = px(256.0);
            let below_sub_y = bar_rect.bottom + px(4.0);
            let sub_y = if below_sub_y + sub_h <= mon_bounds.bottom - 6 {
                below_sub_y
            } else {
                bar_rect.top - px(4.0) - sub_h
            };
            let sub_rect = PhysicalRect::new(bar_rect.left, sub_y, bar_rect.left + sub_w, sub_y + sub_h);
            self.sub_bounds = Some(sub_rect);

            canvas.fill_rounded_rect(sub_rect, 6.0 * s, bg_dark);
            canvas.stroke_rounded_rect(sub_rect, 6.0 * s, border_col, 1.0 * s);

            let cy = sub_rect.top + sub_h / 2;
            let mut sx = sub_rect.left + px(14.0);

            // 3 档线宽圆点
            for (idx, th) in StrokeThickness::ALL.iter().copied().enumerate() {
                let hit_r = px(11.0);
                let hit_box = PhysicalRect::new(sx - hit_r, cy - hit_r, sx + hit_r, cy + hit_r);
                let act = ToolbarAction::SelectThickness(th);
                if thickness == th {
                    canvas.fill_rounded_rect(
                        hit_box,
                        5.0 * s,
                        ColorRgba::from_rgb_u8(76, 194, 255, 0.24),
                    );
                }
                let dot_r = (2.5 + idx as f32 * 1.6) * s;
                canvas.fill_circle(
                    PhysicalPoint::new(sx, cy),
                    dot_r,
                    if thickness == th {
                        ColorRgba::from_rgb_u8(76, 194, 255, 1.0)
                    } else {
                        ColorRgba::from_rgb_u8(190, 195, 206, 0.9)
                    },
                );
                self.hits.push(ToolbarHit {
                    action: act,
                    rect: hit_box,
                });
                sx += px(26.0);
            }

            canvas.draw_line(
                PhysicalPoint::new(sx - px(6.0), sub_rect.top + px(7.0)),
                PhysicalPoint::new(sx - px(6.0), sub_rect.bottom - px(7.0)),
                ColorRgba::from_rgb_u8(255, 255, 255, 0.16),
                1.0 * s,
            );
            sx += px(8.0);

            // 6 色圆点调色盘（马赛克无需选色但保持布局稳定）
            for (idx, rgb) in ANNOTATION_PALETTE.iter().copied().enumerate() {
                let hit_r = px(11.0);
                let hit_box = PhysicalRect::new(sx - hit_r, cy - hit_r, sx + hit_r, cy + hit_r);
                let act = ToolbarAction::SelectColor(idx);
                if color_index == idx {
                    canvas.fill_circle(
                        PhysicalPoint::new(sx, cy),
                        9.5 * s,
                        ColorRgba::from_rgb_u8(255, 255, 255, 0.95),
                    );
                }
                canvas.fill_circle(
                    PhysicalPoint::new(sx, cy),
                    7.2 * s,
                    pixel_to_rgba(rgb, 1.0),
                );
                self.hits.push(ToolbarHit {
                    action: act,
                    rect: hit_box,
                });
                sx += px(25.0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bar_button(
    canvas: &mut OverlayCanvas<'_>,
    rect: PhysicalRect,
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

pub fn pixel_to_rgba(rgb: PixelRgb, alpha: f32) -> ColorRgba {
    ColorRgba::from_rgb_u8(rgb.r, rgb.g, rgb.b, alpha)
}
