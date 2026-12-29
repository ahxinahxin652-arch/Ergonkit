//! 共享图像处理工具栏纯逻辑布局与命中测试模型（ToolbarLayout）
//!
//! @description 统一计算截图模式（Screenshot）与贴图编辑模式（PinEdit）的工具栏防出屏位置、
//!              PerMonitorV2 DPI 缩放尺寸、子调色栏几何及局部/虚拟坐标命中测试，100% 脱离 Win32 与渲染细节
//! @author Ahxin
//! @date 2026-12-29

use crate::common::{
    dpi_scale, DipPoint, DipRect, MonitorInfo, PhysicalPoint, PhysicalRect, PhysicalSize,
    STANDARD_DPI,
};

use super::annotation::{AnnotationTool, StrokeThickness, ANNOTATION_PALETTE};
use super::image_buffer::PixelRgb;

/// 共享工具栏的业务场景模式
///
/// @description 区分全屏截图选区工具栏与桌面贴图悬浮工具栏的右侧操作集
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarMode {
    /// 普通截图模式：撤销 / 重做 / 贴图 / 保存 / 取消 / 完成（复制并退出）
    Screenshot,
    /// 贴图编辑模式：撤销 / 重做 / 复制 / 保存 / 完成（收起工具栏并保留标注）
    PinEdit,
}

/// 统一工具栏按钮动作枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    SelectTool(AnnotationTool),
    SelectColor(usize),
    SelectThickness(StrokeThickness),
    Undo,
    Redo,
    PinSelection,
    CopyImage,
    SavePng,
    Cancel,
    Finish,
}

/// 主工具栏按钮几何与视觉状态描述（坐标为工具栏局部 96-DPI 像素空间）
#[derive(Debug, Clone, Copy)]
pub struct ToolbarButtonSpec {
    pub action: ToolbarAction,
    pub label: &'static str,
    pub rect: DipRect,
    pub selected: bool,
    pub primary: bool,
    pub enabled: bool,
}

/// 线条/笔刷粗细圆点描述
#[derive(Debug, Clone, Copy)]
pub struct ToolbarThicknessSpec {
    pub thickness: StrokeThickness,
    pub hit_rect: DipRect,
    pub center: DipPoint,
    pub dot_radius: f32,
    pub selected: bool,
}

/// 调色板圆点描述
#[derive(Debug, Clone, Copy)]
pub struct ToolbarColorSpec {
    pub index: usize,
    pub color: PixelRgb,
    pub hit_rect: DipRect,
    pub center: DipPoint,
    pub radius: f32,
    pub selected: bool,
}

/// 工具栏内分隔竖线描述
#[derive(Debug, Clone, Copy)]
pub struct ToolbarSeparator {
    pub x: f32,
    pub y0: f32,
    pub y1: f32,
}

/// 完整计算后的共享工具栏布局快照
///
/// @description 同时输出虚拟桌面包围盒 `bounds_virtual`（供独立浮窗定位）与局部几何列表（供 Canvas2D 统一绘制与命中）
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone)]
pub struct ToolbarLayout {
    pub mode: ToolbarMode,
    pub dpi: u32,
    pub scale: f32,
    /// 工具栏（含主栏、可选子栏及抗锯齿外边距）在虚拟桌面上的绝对物理包围盒
    pub bounds_virtual: PhysicalRect,
    /// 主工具栏在 `bounds_virtual` 局部坐标下的矩形
    pub main_bar_local: DipRect,
    /// 粗细/调色子栏在 `bounds_virtual` 局部坐标下的矩形
    pub sub_bar_local: Option<DipRect>,
    pub buttons: Vec<ToolbarButtonSpec>,
    pub separators: Vec<ToolbarSeparator>,
    pub thickness_dots: Vec<ToolbarThicknessSpec>,
    pub color_swatches: Vec<ToolbarColorSpec>,
}

impl ToolbarLayout {
    /// 按目标锚点矩形（截图选区或贴图窗口）与多屏拓扑计算防出屏、按屏 DPI 缩放的完整工具栏布局
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        mode: ToolbarMode,
        anchor_rect: PhysicalRect,
        monitors: &[MonitorInfo],
        active_tool: Option<AnnotationTool>,
        color_index: usize,
        thickness: StrokeThickness,
        can_undo: bool,
        can_redo: bool,
    ) -> Self {
        let center = PhysicalPoint::new(
            anchor_rect.left + anchor_rect.width() / 2,
            anchor_rect.top + anchor_rect.height() / 2,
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
        let bar_h = px(38.0).max(28);
        let tool_w = px(44.0);
        let act_w = px(44.0);
        let finish_w = px(58.0);

        let action_defs: Vec<(ToolbarAction, &'static str, bool, bool)> = match mode {
            ToolbarMode::Screenshot => vec![
                (ToolbarAction::Undo, "撤销", can_undo, false),
                (ToolbarAction::Redo, "重做", can_redo, false),
                (ToolbarAction::PinSelection, "贴图", true, false),
                (ToolbarAction::SavePng, "保存", true, false),
                (ToolbarAction::Cancel, "取消", true, false),
                (ToolbarAction::Finish, "完成", true, true),
            ],
            ToolbarMode::PinEdit => vec![
                (ToolbarAction::Undo, "撤销", can_undo, false),
                (ToolbarAction::Redo, "重做", can_redo, false),
                (ToolbarAction::CopyImage, "复制", true, false),
                (ToolbarAction::SavePng, "保存", true, false),
                (ToolbarAction::Finish, "完成", true, true),
            ],
        };

        let non_primary_actions = action_defs.iter().filter(|a| !a.3).count() as i32;
        let primary_actions = action_defs.iter().filter(|a| a.3).count() as i32;
        let action_count = action_defs.len() as i32;

        let total_w = (pad_x * 2
            + tool_w * (AnnotationTool::ALL.len() as i32)
            + gap * ((AnnotationTool::ALL.len() as i32) - 1)
            + sep_w
            + act_w * non_primary_actions
            + finish_w * primary_actions
            + gap * (action_count - 1).max(0))
        .max(120);

        let anchor_gap = px(8.0);
        let sub_h = px(32.0);
        let sub_w = px(256.0);
        let sub_gap = px(4.0);

        // 水平定位：窄锚点（如小型贴图）优先居中对齐，宽锚点右对齐（Snipaste 习惯），并严格钳位在屏幕内
        let min_x = mon_bounds.left + 8;
        let max_x = (mon_bounds.right - total_w - 8).max(min_x);
        let bar_x = if anchor_rect.width() < total_w {
            (anchor_rect.left + anchor_rect.width() / 2 - total_w / 2).clamp(min_x, max_x)
        } else {
            (anchor_rect.right - total_w).clamp(min_x, max_x)
        };

        // 垂直定位：默认紧贴目标下方；若下方空间不足（考虑展开子栏高度避免抖动翻转），翻至上方；全屏则收入底边内侧
        let extra_below = if active_tool.is_some() {
            sub_gap + sub_h
        } else {
            0
        };
        let below_y = anchor_rect.bottom + anchor_gap;
        let above_y = anchor_rect.top - anchor_gap - bar_h;
        let placed_above: bool;
        let bar_y = if below_y + bar_h + extra_below <= mon_bounds.bottom - 8 {
            placed_above = false;
            below_y
        } else if above_y - extra_below >= mon_bounds.top + 8 {
            placed_above = true;
            above_y
        } else if below_y + bar_h <= mon_bounds.bottom - 8 {
            placed_above = false;
            below_y
        } else if above_y >= mon_bounds.top + 8 {
            placed_above = true;
            above_y
        } else {
            placed_above = false;
            (anchor_rect.bottom - bar_h - 10).clamp(
                mon_bounds.top + 8,
                (mon_bounds.bottom - bar_h - 8).max(mon_bounds.top + 8),
            )
        };

        let main_virtual = PhysicalRect::from_origin_size(
            PhysicalPoint::new(bar_x, bar_y),
            PhysicalSize::new(total_w as u32, bar_h as u32),
        );

        let sub_virtual = if active_tool.is_some() {
            let sub_min_x = mon_bounds.left + 8;
            let sub_max_x = (mon_bounds.right - sub_w - 8).max(sub_min_x);
            let sx = main_virtual.left.clamp(sub_min_x, sub_max_x);
            let sub_below_y = main_virtual.bottom + sub_gap;
            let sub_above_y = main_virtual.top - sub_gap - sub_h;
            let sy = if placed_above {
                if sub_above_y >= mon_bounds.top + 6 {
                    sub_above_y
                } else {
                    sub_below_y.min((mon_bounds.bottom - sub_h - 6).max(mon_bounds.top + 6))
                }
            } else if sub_below_y + sub_h <= mon_bounds.bottom - 6 {
                sub_below_y
            } else {
                sub_above_y.max(mon_bounds.top + 6)
            };
            Some(PhysicalRect::from_origin_size(
                PhysicalPoint::new(sx, sy),
                PhysicalSize::new(sub_w as u32, sub_h as u32),
            ))
        } else {
            None
        };

        // 留出 2px 外边距保护圆角描边抗锯齿不被分层窗口边缘裁切
        let union = match sub_virtual {
            Some(sr) => main_virtual.union(sr),
            None => main_virtual,
        };
        let outer_pad = 2;
        let bounds_virtual = PhysicalRect::new(
            union.left - outer_pad,
            union.top - outer_pad,
            union.right + outer_pad,
            union.bottom + outer_pad,
        );

        let to_local = |r: PhysicalRect| -> DipRect {
            DipRect::new(
                (r.left - bounds_virtual.left) as f32,
                (r.top - bounds_virtual.top) as f32,
                (r.right - bounds_virtual.left) as f32,
                (r.bottom - bounds_virtual.top) as f32,
            )
        };

        let main_bar_local = to_local(main_virtual);
        let sub_bar_local = sub_virtual.map(to_local);

        let mut buttons = Vec::with_capacity(AnnotationTool::ALL.len() + action_defs.len());
        let mut separators = Vec::with_capacity(2);
        let mut thickness_dots = Vec::with_capacity(3);
        let mut color_swatches = Vec::with_capacity(ANNOTATION_PALETTE.len());

        let mut cur_x = main_virtual.left + pad_x;
        let btn_y = main_virtual.top + (bar_h - btn_h) / 2;

        // 1. 7 个标注工具按钮
        for tool in AnnotationTool::ALL {
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + tool_w, btn_y + btn_h);
            buttons.push(ToolbarButtonSpec {
                action: ToolbarAction::SelectTool(tool),
                label: tool.short_label(),
                rect: to_local(r),
                selected: active_tool == Some(tool),
                primary: false,
                enabled: true,
            });
            cur_x += tool_w + gap;
        }

        // 分隔竖线
        let sep_x = cur_x - gap / 2 + sep_w / 2;
        separators.push(ToolbarSeparator {
            x: (sep_x - bounds_virtual.left) as f32,
            y0: (main_virtual.top + px(8.0) - bounds_virtual.top) as f32,
            y1: (main_virtual.bottom - px(8.0) - bounds_virtual.top) as f32,
        });
        cur_x += sep_w - gap;

        // 2. 右侧动作按钮组
        for (action, label, enabled, primary) in action_defs {
            let w = if primary { finish_w } else { act_w };
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + w, btn_y + btn_h);
            buttons.push(ToolbarButtonSpec {
                action,
                label,
                rect: to_local(r),
                selected: false,
                primary,
                enabled,
            });
            cur_x += w + gap;
        }

        // 3. 粗细 + 6 色调色子栏
        if let Some(sv) = sub_virtual {
            let cy = sv.top + sub_h / 2;
            let mut sx = sv.left + px(14.0);
            let hit_r = px(11.0);

            for (idx, th) in StrokeThickness::ALL.iter().copied().enumerate() {
                let hit_box = PhysicalRect::new(sx - hit_r, cy - hit_r, sx + hit_r, cy + hit_r);
                thickness_dots.push(ToolbarThicknessSpec {
                    thickness: th,
                    hit_rect: to_local(hit_box),
                    center: DipPoint::new(
                        (sx - bounds_virtual.left) as f32,
                        (cy - bounds_virtual.top) as f32,
                    ),
                    dot_radius: (2.5 + idx as f32 * 1.6) * s,
                    selected: thickness == th,
                });
                sx += px(26.0);
            }

            let sub_sep_x = sx - px(6.0);
            separators.push(ToolbarSeparator {
                x: (sub_sep_x - bounds_virtual.left) as f32,
                y0: (sv.top + px(7.0) - bounds_virtual.top) as f32,
                y1: (sv.bottom - px(7.0) - bounds_virtual.top) as f32,
            });
            sx += px(8.0);

            for (idx, rgb) in ANNOTATION_PALETTE.iter().copied().enumerate() {
                let hit_box = PhysicalRect::new(sx - hit_r, cy - hit_r, sx + hit_r, cy + hit_r);
                color_swatches.push(ToolbarColorSpec {
                    index: idx,
                    color: rgb,
                    hit_rect: to_local(hit_box),
                    center: DipPoint::new(
                        (sx - bounds_virtual.left) as f32,
                        (cy - bounds_virtual.top) as f32,
                    ),
                    radius: 7.2 * s,
                    selected: color_index == idx,
                });
                sx += px(25.0);
            }
        }

        Self {
            mode,
            dpi,
            scale: s,
            bounds_virtual,
            main_bar_local,
            sub_bar_local,
            buttons,
            separators,
            thickness_dots,
            color_swatches,
        }
    }

    pub const fn width_px(&self) -> u32 {
        let w = self.bounds_virtual.width();
        if w > 1 { w as u32 } else { 1 }
    }

    pub const fn height_px(&self) -> u32 {
        let h = self.bounds_virtual.height();
        if h > 1 { h as u32 } else { 1 }
    }

    /// 局部坐标是否落入主栏或子栏实体区域内（空白缝隙返回 false）
    pub fn contains_local(&self, pt: DipPoint) -> bool {
        self.main_bar_local.contains(pt)
            || self.sub_bar_local.is_some_and(|r| r.contains(pt))
    }

    /// 虚拟桌面坐标是否落入主栏或子栏实体区域内
    pub fn contains_virtual(&self, pt: PhysicalPoint) -> bool {
        let local = DipPoint::new(
            (pt.x - self.bounds_virtual.left) as f32,
            (pt.y - self.bounds_virtual.top) as f32,
        );
        self.contains_local(local)
    }

    /// 局部坐标命中测试
    pub fn hit_test_local(&self, pt: DipPoint) -> Option<ToolbarAction> {
        for btn in self.buttons.iter().rev() {
            if btn.enabled && btn.rect.contains(pt) {
                return Some(btn.action);
            }
        }
        for dot in self.thickness_dots.iter().rev() {
            if dot.hit_rect.contains(pt) {
                return Some(ToolbarAction::SelectThickness(dot.thickness));
            }
        }
        for sw in self.color_swatches.iter().rev() {
            if sw.hit_rect.contains(pt) {
                return Some(ToolbarAction::SelectColor(sw.index));
            }
        }
        None
    }

    /// 虚拟桌面坐标命中测试
    pub fn hit_test_virtual(&self, pt: PhysicalPoint) -> Option<ToolbarAction> {
        let local = DipPoint::new(
            (pt.x - self.bounds_virtual.left) as f32,
            (pt.y - self.bounds_virtual.top) as f32,
        );
        self.hit_test_local(local)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn primary_monitor() -> MonitorInfo {
        MonitorInfo {
            name: String::from(r"\\.\DISPLAY1"),
            bounds: PhysicalRect::new(0, 0, 1920, 1080),
            work_area: PhysicalRect::new(0, 0, 1920, 1040),
            dpi: 96,
            is_primary: true,
        }
    }

    #[test]
    fn screenshot_and_pin_modes_expose_expected_actions_and_hit_test() {
        let mon = [primary_monitor()];
        let anchor = PhysicalRect::new(400, 300, 1000, 700);

        let ss = ToolbarLayout::compute(
            ToolbarMode::Screenshot,
            anchor,
            &mon,
            Some(AnnotationTool::Arrow),
            0,
            StrokeThickness::Medium,
            true,
            false,
        );
        assert!(ss.sub_bar_local.is_some());
        assert!(ss.buttons.iter().any(|b| b.action == ToolbarAction::PinSelection));
        assert!(ss.buttons.iter().any(|b| b.action == ToolbarAction::Cancel));
        assert!(!ss.buttons.iter().any(|b| b.action == ToolbarAction::CopyImage));

        let pin = ToolbarLayout::compute(
            ToolbarMode::PinEdit,
            anchor,
            &mon,
            Some(AnnotationTool::Rect),
            2,
            StrokeThickness::Thick,
            false,
            true,
        );
        assert!(pin.sub_bar_local.is_some());
        assert!(pin.buttons.iter().any(|b| b.action == ToolbarAction::CopyImage));
        assert!(!pin.buttons.iter().any(|b| b.action == ToolbarAction::PinSelection));

        // 命中测试：点击“复制”按钮中心应精确命中 CopyImage
        let copy_btn = pin
            .buttons
            .iter()
            .find(|b| b.action == ToolbarAction::CopyImage)
            .unwrap();
        let center = DipPoint::new(
            (copy_btn.rect.left + copy_btn.rect.right) * 0.5,
            (copy_btn.rect.top + copy_btn.rect.bottom) * 0.5,
        );
        assert_eq!(pin.hit_test_local(center), Some(ToolbarAction::CopyImage));
    }

    #[test]
    fn narrow_pin_centers_toolbar_and_flips_above_near_bottom() {
        let mon = [primary_monitor()];
        let near_bottom_pin = PhysicalRect::new(800, 920, 960, 1060);
        let layout = ToolbarLayout::compute(
            ToolbarMode::PinEdit,
            near_bottom_pin,
            &mon,
            Some(AnnotationTool::Freehand),
            0,
            StrokeThickness::Medium,
            false,
            false,
        );
        // 翻转到贴图上方且整体不越出屏幕上界
        assert!(layout.bounds_virtual.bottom <= near_bottom_pin.top + 2);
        assert!(layout.bounds_virtual.top >= 0);
    }
}
