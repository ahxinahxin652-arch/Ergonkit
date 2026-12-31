//! 共享图像处理图标工具栏纯逻辑布局与命中测试模型（ToolbarLayout）
//!
//! @description 统一计算截图模式（Screenshot）与贴图编辑模式（PinEdit）的紧凑纯图标工具栏防出屏位置、
//!              PerMonitorV2 DPI 缩放尺寸、子调色栏、防裁切透明悬浮提示带（Tooltip Band）与命中测试，100% 脱离 Win32
//! @author Ahxin
//! @date 2026-12-29

use crate::common::{
    dpi_scale, DipPoint, DipRect, MonitorInfo, PhysicalPoint, PhysicalRect, PhysicalSize, TextKey,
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
    /// 普通截图模式：7 标注工具 | 撤销 / 重做 | 取消 / 贴图 / 保存 / 完成复制
    Screenshot,
    /// 贴图编辑模式：7 标注工具 | 撤销 / 重做 | 复制 / 保存 / 完成收起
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

impl ToolbarAction {
    /// 返回该动作对应的多语言悬浮提示键（供鼠标悬停图标时从当前单语言 LocaleCatalog 取词）
    pub const fn tooltip_key(self, mode: ToolbarMode) -> Option<TextKey> {
        match self {
            Self::SelectTool(AnnotationTool::Rect) => Some(TextKey::ToolRect),
            Self::SelectTool(AnnotationTool::Ellipse) => Some(TextKey::ToolEllipse),
            Self::SelectTool(AnnotationTool::Arrow) => Some(TextKey::ToolArrow),
            Self::SelectTool(AnnotationTool::Freehand) => Some(TextKey::ToolFreehand),
            Self::SelectTool(AnnotationTool::Mosaic) => Some(TextKey::ToolMosaic),
            Self::SelectTool(AnnotationTool::StepBadge) => Some(TextKey::ToolStepBadge),
            Self::SelectTool(AnnotationTool::Text) => Some(TextKey::ToolText),
            Self::Undo => Some(TextKey::ToolUndo),
            Self::Redo => Some(TextKey::ToolRedo),
            Self::PinSelection => Some(TextKey::ToolPin),
            Self::CopyImage => Some(TextKey::ToolCopy),
            Self::SavePng => Some(TextKey::ToolSave),
            Self::Cancel => Some(TextKey::ToolCancel),
            Self::Finish => match mode {
                ToolbarMode::Screenshot => Some(TextKey::ToolFinish),
                ToolbarMode::PinEdit => Some(TextKey::ToolFinishPin),
            },
            Self::SelectColor(_) | Self::SelectThickness(_) => None,
        }
    }
}

/// 主工具栏图标按钮几何与视觉状态描述（坐标为工具栏局部 96-DPI 像素空间）
#[derive(Debug, Clone, Copy)]
pub struct ToolbarButtonSpec {
    pub action: ToolbarAction,
    pub rect: DipRect,
    pub selected: bool,
    pub primary: bool,
    pub enabled: bool,
}

/// 工具栏连续大小滑块几何与状态描述（局部 96-DPI 像素空间）
///
/// @description 支持鼠标点击/拖拽连续滑动及左右方向键微调，并附带实时比例预览圆点与数值读数
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, Copy)]
pub struct ToolbarSizeSliderSpec {
    pub hit_rect: DipRect,
    pub track_rect: DipRect,
    pub thumb_center: DipPoint,
    pub thumb_radius: f32,
    pub preview_dot_center: DipPoint,
    pub preview_dot_radius: f32,
    pub preview_color: PixelRgb,
    pub value_rect: DipRect,
    pub thickness: StrokeThickness,
    pub display_value: u16,
}

impl ToolbarSizeSliderSpec {
    /// 根据工具栏局部 X 坐标反算滑块对应的连续粗细/字号挡位
    pub fn thickness_from_local_x(&self, local_x: f32) -> StrokeThickness {
        let w = self.track_rect.width().max(1.0);
        let t = (local_x - self.track_rect.left) / w;
        StrokeThickness::from_normalized(t)
    }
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

/// 完整计算后的共享图标工具栏布局快照
///
/// @description 输出总虚拟桌面包围盒 `bounds_virtual`（含透明悬浮提示预留带，悬停零重建零裁切）、
///              主栏实区、可选调色子栏、悬浮提示带与全部图标/分隔线局部几何
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone)]
pub struct ToolbarLayout {
    pub mode: ToolbarMode,
    pub dpi: u32,
    pub scale: f32,
    /// 工具栏（含主栏、可选子栏、透明悬浮提示带及抗锯齿外边距）在虚拟桌面上的总包围盒
    pub bounds_virtual: PhysicalRect,
    /// 主图标工具栏实体在虚拟桌面上的物理矩形
    pub main_bar_virtual: PhysicalRect,
    /// 主工具栏在 `bounds_virtual` 局部坐标下的矩形
    pub main_bar_local: DipRect,
    /// 粗细/调色子栏在 `bounds_virtual` 局部坐标下的矩形
    pub sub_bar_local: Option<DipRect>,
    /// 悬浮文字提示气泡专用渲染带（空悬停时全透明穿透，悬停图标时零重建即刻绘制）
    pub tooltip_band_local: DipRect,
    pub buttons: Vec<ToolbarButtonSpec>,
    pub separators: Vec<ToolbarSeparator>,
    pub size_slider: Option<ToolbarSizeSliderSpec>,
    pub color_swatches: Vec<ToolbarColorSpec>,
}

impl ToolbarLayout {
    /// 按目标锚点矩形（截图选区或贴图窗口）与多屏拓扑计算 Snipaste 风格紧凑纯图标工具栏布局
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

        // Snipaste 风格紧凑正方图标按钮（30×28 DIP），整栏比纯文字栏精简 ~35%
        let pad_x = px(6.0);
        let gap = px(2.0);
        let sep_w = px(9.0);
        let btn_w = px(30.0);
        let btn_h = px(28.0);
        let bar_h = px(36.0).max(28);

        let history_defs: [(ToolbarAction, bool); 2] = [
            (ToolbarAction::Undo, can_undo),
            (ToolbarAction::Redo, can_redo),
        ];
        // 对齐 Snipaste 右侧动作组顺序：截图态 [×][📌][💾][✓]，贴图态 [⧉][💾][✓]
        let right_defs: Vec<(ToolbarAction, bool)> = match mode {
            ToolbarMode::Screenshot => vec![
                (ToolbarAction::Cancel, false),
                (ToolbarAction::PinSelection, false),
                (ToolbarAction::SavePng, false),
                (ToolbarAction::Finish, true),
            ],
            ToolbarMode::PinEdit => vec![
                (ToolbarAction::CopyImage, false),
                (ToolbarAction::SavePng, false),
                (ToolbarAction::Finish, true),
            ],
        };

        let tool_count = AnnotationTool::ALL.len() as i32;
        let hist_count = history_defs.len() as i32;
        let right_count = right_defs.len() as i32;

        let group_w = |n: i32| -> i32 { btn_w * n + gap * (n - 1).max(0) };
        let total_w = (pad_x * 2
            + group_w(tool_count)
            + sep_w
            + group_w(hist_count)
            + sep_w
            + group_w(right_count))
        .max(120);

        let anchor_gap = px(8.0);
        let sub_h = px(32.0);
        let sub_w = px(308.0);
        let sub_gap = px(4.0);
        let tip_h = px(24.0);
        let tip_gap = px(4.0);

        // 水平定位：窄锚点居中对齐，宽锚点右对齐（Snipaste 习惯），并钳位在屏幕内
        let min_x = mon_bounds.left + 8;
        let max_x = (mon_bounds.right - total_w - 8).max(min_x);
        let bar_x = if anchor_rect.width() < total_w {
            (anchor_rect.left + anchor_rect.width() / 2 - total_w / 2).clamp(min_x, max_x)
        } else {
            (anchor_rect.right - total_w).clamp(min_x, max_x)
        };

        // 垂直定位：默认紧贴目标下方；空间不足翻至上方；全屏则收入底边内侧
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

        // 计算悬浮提示带位置：始终位于子调色栏的对侧（不遮挡子栏），若遇屏幕顶/底边自动翻转
        let sub_is_above = sub_virtual.is_some_and(|sv| sv.bottom <= main_virtual.top);
        let tip_above_y = main_virtual.top - tip_gap - tip_h;
        let tip_below_y = main_virtual.bottom + tip_gap;
        let prefer_tip_above = if sub_is_above {
            false
        } else {
            !placed_above
        };
        let tip_y = if prefer_tip_above {
            if tip_above_y >= mon_bounds.top + 2 {
                tip_above_y
            } else {
                match sub_virtual {
                    Some(sv) if sv.top >= main_virtual.bottom => sv.bottom + tip_gap,
                    _ => tip_below_y,
                }
            }
        } else if tip_below_y + tip_h <= mon_bounds.bottom - 2 {
            tip_below_y
        } else {
            match sub_virtual {
                Some(sv) if sv.bottom <= main_virtual.top => (sv.top - tip_gap - tip_h).max(mon_bounds.top + 2),
                _ => tip_above_y.max(mon_bounds.top + 2),
            }
        };
        let tooltip_virtual = PhysicalRect::from_origin_size(
            PhysicalPoint::new(main_virtual.left, tip_y),
            PhysicalSize::new(total_w as u32, tip_h as u32),
        );

        let mut union = main_virtual.union(tooltip_virtual);
        if let Some(sr) = sub_virtual {
            union = union.union(sr);
        }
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
        let tooltip_band_local = to_local(tooltip_virtual);

        let mut buttons =
            Vec::with_capacity(AnnotationTool::ALL.len() + history_defs.len() + right_defs.len());
        let mut separators = Vec::with_capacity(3);
        let mut size_slider: Option<ToolbarSizeSliderSpec> = None;
        let mut color_swatches = Vec::with_capacity(ANNOTATION_PALETTE.len());

        let mut cur_x = main_virtual.left + pad_x;
        let btn_y = main_virtual.top + (bar_h - btn_h) / 2;
        let sep_y0 = (main_virtual.top + px(8.0) - bounds_virtual.top) as f32;
        let sep_y1 = (main_virtual.bottom - px(8.0) - bounds_virtual.top) as f32;

        // 1. 7 个标注工具图标按钮
        for (idx, tool) in AnnotationTool::ALL.iter().copied().enumerate() {
            if idx > 0 {
                cur_x += gap;
            }
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + btn_w, btn_y + btn_h);
            buttons.push(ToolbarButtonSpec {
                action: ToolbarAction::SelectTool(tool),
                rect: to_local(r),
                selected: active_tool == Some(tool),
                primary: false,
                enabled: true,
            });
            cur_x += btn_w;
        }

        // 分隔线 1（标注工具 | 撤销重做）
        separators.push(ToolbarSeparator {
            x: (cur_x + sep_w / 2 - bounds_virtual.left) as f32,
            y0: sep_y0,
            y1: sep_y1,
        });
        cur_x += sep_w;

        // 2. 撤销 / 重做图标按钮
        for (idx, (action, enabled)) in history_defs.iter().copied().enumerate() {
            if idx > 0 {
                cur_x += gap;
            }
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + btn_w, btn_y + btn_h);
            buttons.push(ToolbarButtonSpec {
                action,
                rect: to_local(r),
                selected: false,
                primary: false,
                enabled,
            });
            cur_x += btn_w;
        }

        // 分隔线 2（撤销重做 | 结束操作）
        separators.push(ToolbarSeparator {
            x: (cur_x + sep_w / 2 - bounds_virtual.left) as f32,
            y0: sep_y0,
            y1: sep_y1,
        });
        cur_x += sep_w;

        // 3. 右侧动作图标按钮
        for (idx, (action, primary)) in right_defs.iter().copied().enumerate() {
            if idx > 0 {
                cur_x += gap;
            }
            let r = PhysicalRect::new(cur_x, btn_y, cur_x + btn_w, btn_y + btn_h);
            buttons.push(ToolbarButtonSpec {
                action,
                rect: to_local(r),
                selected: false,
                primary,
                enabled: true,
            });
            cur_x += btn_w;
        }

        // 4. 连续大小滑块 + 6 色调色子栏
        if let (Some(sv), Some(tool)) = (sub_virtual, active_tool) {
            let cy = sv.top + sub_h / 2;
            let hit_r = px(11.0);
            let local_cy = (cy - bounds_virtual.top) as f32;

            // 左侧实时比例预览圆点（半径 2.2..=7.0 DIP 随滑块连续缩放，同步展示当前配色）
            let dot_cx = sv.left + px(14.0);
            let dot_r = (2.2 + thickness.normalized() * 4.8) * s;
            let preview_color = ANNOTATION_PALETTE
                .get(color_index)
                .copied()
                .unwrap_or(ANNOTATION_PALETTE[0]);

            // 中部连续滑块轨道（82 DIP 宽 × 4 DIP 高，热区覆盖整条子栏高度便于随手抓拖）
            let track_left = sv.left + px(28.0);
            let track_w = px(82.0).max(40);
            let track_right = track_left + track_w;
            let track_half_h = (2.0 * s).max(1.5);
            let track_rect = DipRect::new(
                (track_left - bounds_virtual.left) as f32,
                local_cy - track_half_h,
                (track_right - bounds_virtual.left) as f32,
                local_cy + track_half_h,
            );
            let thumb_x = track_rect.left + thickness.normalized() * track_rect.width();
            let slider_hit_rect = DipRect::new(
                (track_left - px(6.0) - bounds_virtual.left) as f32,
                (sv.top + px(2.0) - bounds_virtual.top) as f32,
                (track_right + px(6.0) - bounds_virtual.left) as f32,
                (sv.bottom - px(2.0) - bounds_virtual.top) as f32,
            );

            // 紧凑实时数值读数（26 DIP 宽）
            let val_left = track_right + px(6.0);
            let val_right = val_left + px(24.0);
            let value_rect = DipRect::new(
                (val_left - bounds_virtual.left) as f32,
                (sv.top - bounds_virtual.top) as f32,
                (val_right - bounds_virtual.left) as f32,
                (sv.bottom - bounds_virtual.top) as f32,
            );

            size_slider = Some(ToolbarSizeSliderSpec {
                hit_rect: slider_hit_rect,
                track_rect,
                thumb_center: DipPoint::new(thumb_x, local_cy),
                thumb_radius: 5.5 * s,
                preview_dot_center: DipPoint::new((dot_cx - bounds_virtual.left) as f32, local_cy),
                preview_dot_radius: dot_r,
                preview_color,
                value_rect,
                thickness,
                display_value: thickness.display_value(tool),
            });

            let sub_sep_x = val_right + px(4.0);
            separators.push(ToolbarSeparator {
                x: (sub_sep_x - bounds_virtual.left) as f32,
                y0: (sv.top + px(7.0) - bounds_virtual.top) as f32,
                y1: (sv.bottom - px(7.0) - bounds_virtual.top) as f32,
            });
            let mut sx = sub_sep_x + px(14.0);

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
            main_bar_virtual: main_virtual,
            main_bar_local,
            sub_bar_local,
            tooltip_band_local,
            buttons,
            separators,
            size_slider,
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

    /// 局部坐标是否落入主栏或子栏实体区域内（透明悬浮提示带返回 false 保持穿透）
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

    /// 局部坐标悬停探测（返回 `(命中的动作, 是否可点击启用)`；禁用中的撤销/重做也会返回以展示提示说明）
    pub fn hover_test_local(&self, pt: DipPoint) -> Option<(ToolbarAction, bool)> {
        for btn in self.buttons.iter().rev() {
            if btn.rect.contains(pt) {
                return Some((btn.action, btn.enabled));
            }
        }
        if let Some(slider) = self.size_slider.as_ref() {
            if slider.hit_rect.contains(pt) {
                return Some((
                    ToolbarAction::SelectThickness(slider.thickness_from_local_x(pt.x)),
                    true,
                ));
            }
        }
        for sw in self.color_swatches.iter().rev() {
            if sw.hit_rect.contains(pt) {
                return Some((ToolbarAction::SelectColor(sw.index), true));
            }
        }
        None
    }

    /// 虚拟桌面坐标悬停探测
    pub fn hover_test_virtual(&self, pt: PhysicalPoint) -> Option<(ToolbarAction, bool)> {
        let local = DipPoint::new(
            (pt.x - self.bounds_virtual.left) as f32,
            (pt.y - self.bounds_virtual.top) as f32,
        );
        self.hover_test_local(local)
    }

    /// 局部坐标可点击命中测试（仅返回当前已启用的可交互控件）
    pub fn hit_test_local(&self, pt: DipPoint) -> Option<ToolbarAction> {
        self.hover_test_local(pt)
            .and_then(|(act, enabled)| if enabled { Some(act) } else { None })
    }

    /// 局部坐标是否命中连续大小滑块，命中则返回对应档位
    pub fn size_slider_hit_local(&self, pt: DipPoint) -> Option<StrokeThickness> {
        let slider = self.size_slider.as_ref()?;
        if slider.hit_rect.contains(pt) {
            Some(slider.thickness_from_local_x(pt.x))
        } else {
            None
        }
    }

    /// 拖拽滑块期间根据任意局部 X 坐标（含拖出滑块外沿）计算钳位后的挡位
    pub fn size_slider_drag_local_x(&self, local_x: f32) -> Option<StrokeThickness> {
        self.size_slider
            .as_ref()
            .map(|s| s.thickness_from_local_x(local_x))
    }

    /// 虚拟桌面坐标是否命中连续大小滑块，命中则返回对应档位
    pub fn size_slider_hit_virtual(&self, pt: PhysicalPoint) -> Option<StrokeThickness> {
        let local = DipPoint::new(
            (pt.x - self.bounds_virtual.left) as f32,
            (pt.y - self.bounds_virtual.top) as f32,
        );
        self.size_slider_hit_local(local)
    }

    /// 拖拽滑块期间根据任意虚拟桌面 X 坐标计算钳位后的挡位
    pub fn size_slider_drag_virtual_x(&self, virtual_x: i32) -> Option<StrokeThickness> {
        self.size_slider_drag_local_x((virtual_x - self.bounds_virtual.left) as f32)
    }

    /// 虚拟桌面坐标可点击命中测试
    pub fn hit_test_virtual(&self, pt: PhysicalPoint) -> Option<ToolbarAction> {
        self.hover_test_virtual(pt)
            .and_then(|(act, enabled)| if enabled { Some(act) } else { None })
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
            StrokeThickness::DEFAULT,
            true,
            false,
        );
        assert!(ss.sub_bar_local.is_some());
        assert!(ss.size_slider.is_some());
        assert_eq!(ss.separators.len(), 3); // 2 条主栏分组线 + 1 条子栏分隔线
        assert!(ss.buttons.iter().any(|b| b.action == ToolbarAction::PinSelection));
        assert!(ss.buttons.iter().any(|b| b.action == ToolbarAction::Cancel));
        assert!(!ss.buttons.iter().any(|b| b.action == ToolbarAction::CopyImage));
        // 提示带不与子调色栏重叠
        let sub = ss.sub_bar_local.unwrap();
        assert!(ss.tooltip_band_local.bottom <= ss.main_bar_local.top || ss.tooltip_band_local.top >= sub.bottom);

        // 连续滑块左端映射至最小档、右端映射至最大档
        let slider = ss.size_slider.unwrap();
        assert_eq!(
            slider.thickness_from_local_x(slider.track_rect.left),
            StrokeThickness::new(StrokeThickness::MIN_LEVEL)
        );
        assert_eq!(
            slider.thickness_from_local_x(slider.track_rect.right),
            StrokeThickness::new(StrokeThickness::MAX_LEVEL)
        );

        let pin = ToolbarLayout::compute(
            ToolbarMode::PinEdit,
            anchor,
            &mon,
            Some(AnnotationTool::Rect),
            2,
            StrokeThickness::new(12),
            false,
            true,
        );
        assert!(pin.sub_bar_local.is_some());
        assert!(pin.buttons.iter().any(|b| b.action == ToolbarAction::CopyImage));
        assert!(!pin.buttons.iter().any(|b| b.action == ToolbarAction::PinSelection));

        // 命中测试：点击“复制”图标中心应精确命中 CopyImage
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
        assert_eq!(
            ToolbarAction::SelectTool(AnnotationTool::Mosaic).tooltip_key(ToolbarMode::Screenshot),
            Some(TextKey::ToolMosaic)
        );
        assert_eq!(
            ToolbarAction::Finish.tooltip_key(ToolbarMode::PinEdit),
            Some(TextKey::ToolFinishPin)
        );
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
            StrokeThickness::DEFAULT,
            false,
            false,
        );
        // 主工具栏实体翻转到贴图上方且整体不越出屏幕上界
        assert!(layout.main_bar_virtual.bottom <= near_bottom_pin.top);
        assert!(layout.bounds_virtual.top >= 0);
    }
}
