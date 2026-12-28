//! 轻量矢量/马赛克/文字标注模型与撤销重做栈（UndoRedoStack）
//!
//! @description 完整覆盖矩形、椭圆、箭头、自由画笔、马赛克、自动递增序号气泡与文字 7 类高频标注图元，以及不可变撤销重做栈
//! @author Ahxin
//! @date 2026-12-28

use crate::common::{PhysicalPoint, PhysicalRect};
use crate::screenshot::image_buffer::PixelRgb;

/// 7 类高频截图标注工具
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotationTool {
    #[default]
    Rect,
    Ellipse,
    Arrow,
    Freehand,
    Mosaic,
    StepBadge,
    Text,
}

impl AnnotationTool {
    pub const ALL: [Self; 7] = [
        Self::Rect,
        Self::Ellipse,
        Self::Arrow,
        Self::Freehand,
        Self::Mosaic,
        Self::StepBadge,
        Self::Text,
    ];

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Rect => "矩形",
            Self::Ellipse => "椭圆",
            Self::Arrow => "箭头",
            Self::Freehand => "画笔",
            Self::Mosaic => "马赛克",
            Self::StepBadge => "序号",
            Self::Text => "文字",
        }
    }
}

/// 6 色高频标注调色板
pub const ANNOTATION_PALETTE: [PixelRgb; 6] = [
    PixelRgb::new(255, 59, 48),   // 醒目红（默认）
    PixelRgb::new(255, 149, 0),   // 活力橙
    PixelRgb::new(255, 204, 0),   // 明亮黄
    PixelRgb::new(52, 199, 89),   // 翡翠绿
    PixelRgb::new(10, 132, 255),  // 科技蓝
    PixelRgb::new(255, 255, 255), // 纯净白
];

/// 3 档画笔/线条粗细（物理像素基准）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StrokeThickness {
    Thin,
    #[default]
    Medium,
    Thick,
}

impl StrokeThickness {
    pub const ALL: [Self; 3] = [Self::Thin, Self::Medium, Self::Thick];

    pub const fn stroke_px(self) -> f32 {
        match self {
            Self::Thin => 2.0,
            Self::Medium => 4.0,
            Self::Thick => 6.5,
        }
    }

    pub const fn mosaic_radius_px(self) -> i32 {
        match self {
            Self::Thin => 10,
            Self::Medium => 18,
            Self::Thick => 28,
        }
    }

    pub const fn font_size_px(self) -> f32 {
        match self {
            Self::Thin => 16.0,
            Self::Medium => 22.0,
            Self::Thick => 30.0,
        }
    }
}

/// 单条不可变标注图元（坐标均为虚拟桌面物理像素，保证导出 1:1 像素对齐）
///
/// @description 压入 UndoRedoStack 的最小原子单元
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationItem {
    Rect {
        rect: PhysicalRect,
        color: PixelRgb,
        stroke_px: f32,
    },
    Ellipse {
        rect: PhysicalRect,
        color: PixelRgb,
        stroke_px: f32,
    },
    Arrow {
        start: PhysicalPoint,
        end: PhysicalPoint,
        color: PixelRgb,
        stroke_px: f32,
    },
    Freehand {
        points: Vec<PhysicalPoint>,
        color: PixelRgb,
        stroke_px: f32,
    },
    Mosaic {
        points: Vec<PhysicalPoint>,
        brush_radius_px: i32,
        block_px: u32,
    },
    StepBadge {
        center: PhysicalPoint,
        number: u32,
        color: PixelRgb,
        radius_px: f32,
    },
    Text {
        anchor: PhysicalPoint,
        text: String,
        color: PixelRgb,
        font_size_px: f32,
    },
}

/// 箭头几何求解结果（杆终点 + 箭头三角形三个顶点）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrowGeometry {
    pub shaft_end: (f32, f32),
    pub tip: (f32, f32),
    pub wing_left: (f32, f32),
    pub wing_right: (f32, f32),
}

/// 求解优雅箭头多边形几何坐标
pub fn compute_arrow_geometry(
    start: PhysicalPoint,
    end: PhysicalPoint,
    stroke_px: f32,
) -> Option<ArrowGeometry> {
    let dx = (end.x - start.x) as f32;
    let dy = (end.y - start.y) as f32;
    let len = dx.hypot(dy);
    if len < 3.0 {
        return None;
    }

    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let head_len = (stroke_px * 4.2).clamp(12.0, 32.0).min(len * 0.75);
    let head_half_w = head_len * 0.52;

    let tip = (end.x as f32, end.y as f32);
    let base_x = tip.0 - ux * head_len;
    let base_y = tip.1 - uy * head_len;

    Some(ArrowGeometry {
        shaft_end: (tip.0 - ux * (head_len * 0.72), tip.1 - uy * (head_len * 0.72)),
        tip,
        wing_left: (base_x + px * head_half_w, base_y + py * head_half_w),
        wing_right: (base_x - px * head_half_w, base_y - py * head_half_w),
    })
}

/// 标注撤销/重做历史栈与文档模型
///
/// @description 支持 Ctrl+Z 撤销、Ctrl+Y 重做，并在撤销序号气泡后自动回退下一个序号计数
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Default)]
pub struct UndoRedoStack {
    done: Vec<AnnotationItem>,
    undone: Vec<AnnotationItem>,
}

impl UndoRedoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn items(&self) -> &[AnnotationItem] {
        &self.done
    }

    pub fn is_empty(&self) -> bool {
        self.done.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    /// 提交新标注项并清空重做分支
    pub fn push(&mut self, item: AnnotationItem) {
        self.done.push(item);
        self.undone.clear();
    }

    /// 撤销最近一条标注（Ctrl+Z）
    pub fn undo(&mut self) -> bool {
        if let Some(item) = self.done.pop() {
            self.undone.push(item);
            true
        } else {
            false
        }
    }

    /// 重做最近一条撤销的标注（Ctrl+Y）
    pub fn redo(&mut self) -> bool {
        if let Some(item) = self.undone.pop() {
            self.done.push(item);
            true
        } else {
            false
        }
    }

    /// 清空全部标注
    pub fn clear(&mut self) {
        self.done.clear();
        self.undone.clear();
    }

    /// 计算下一枚序号气泡的编号（自动统计当前有效 StepBadge 数量 + 1）
    pub fn next_step_number(&self) -> u32 {
        let count = self
            .done
            .iter()
            .filter(|i| matches!(i, AnnotationItem::StepBadge { .. }))
            .count();
        (count as u32).saturating_add(1)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_stack_rolls_back_step_badge_counter() {
        let mut stack = UndoRedoStack::new();
        assert_eq!(stack.next_step_number(), 1);

        stack.push(AnnotationItem::StepBadge {
            center: PhysicalPoint::new(10, 10),
            number: 1,
            color: ANNOTATION_PALETTE[0],
            radius_px: 14.0,
        });
        assert_eq!(stack.next_step_number(), 2);

        stack.push(AnnotationItem::Rect {
            rect: PhysicalRect::new(20, 20, 80, 60),
            color: ANNOTATION_PALETTE[0],
            stroke_px: 4.0,
        });
        assert!(stack.undo());
        assert!(stack.undo());
        assert_eq!(stack.next_step_number(), 1);

        assert!(stack.redo());
        assert_eq!(stack.next_step_number(), 2);

        // 新提交会清空 redo 分支
        stack.push(AnnotationItem::Text {
            anchor: PhysicalPoint::new(0, 0),
            text: String::from("测试标注"),
            color: ANNOTATION_PALETTE[4],
            font_size_px: 20.0,
        });
        assert!(!stack.can_redo());
    }

    #[test]
    fn arrow_geometry_computes_symmetric_wings() {
        let geo = compute_arrow_geometry(
            PhysicalPoint::new(0, 0),
            PhysicalPoint::new(100, 0),
            4.0,
        )
        .unwrap();
        assert_eq!(geo.tip, (100.0, 0.0));
        assert!((geo.wing_left.0 - geo.wing_right.0).abs() < 0.01);
        assert!((geo.wing_left.1 + geo.wing_right.1).abs() < 0.01);
        assert!(geo.shaft_end.0 < 100.0);
    }
}
