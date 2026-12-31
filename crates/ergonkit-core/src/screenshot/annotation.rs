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

/// 连续可调画笔/线条/字号大小挡位（1..=20，物理像素基准）
///
/// @description 取代原 3 档离散粗细，支持工具栏滑块连续拖拽与左右方向键逐级微调：
///              线条 `1..=20 px`、文字 `14..=52 px`、马赛克半径 `5..=50 px`、
///              序号气泡半径 `10..=29 px`，默认档位 `4`
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct StrokeThickness(u8);

impl Default for StrokeThickness {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl StrokeThickness {
    pub const MIN_LEVEL: u8 = 1;
    pub const MAX_LEVEL: u8 = 20;
    pub const DEFAULT: Self = Self(4);

    /// 构造并钳位至 `[MIN_LEVEL, MAX_LEVEL]`
    pub const fn new(level: u8) -> Self {
        if level < Self::MIN_LEVEL {
            Self(Self::MIN_LEVEL)
        } else if level > Self::MAX_LEVEL {
            Self(Self::MAX_LEVEL)
        } else {
            Self(level)
        }
    }

    /// 获取当前整数挡位（`1..=20`）
    pub const fn level(self) -> u8 {
        self.0
    }

    /// 按相对步进微调（如左右键 `-1` / `+1`），自动钳位边界
    pub const fn step(self, delta: i8) -> Self {
        let next = (self.0 as i16) + (delta as i16);
        if next < Self::MIN_LEVEL as i16 {
            Self(Self::MIN_LEVEL)
        } else if next > Self::MAX_LEVEL as i16 {
            Self(Self::MAX_LEVEL)
        } else {
            Self(next as u8)
        }
    }

    /// 归一化进度 `0.0..=1.0`（供滑块轨道与预览点尺寸映射）
    pub fn normalized(self) -> f32 {
        f32::from(self.0 - Self::MIN_LEVEL) / f32::from(Self::MAX_LEVEL - Self::MIN_LEVEL)
    }

    /// 由 `0.0..=1.0` 归一化滑块位置反算最近整数挡位
    pub fn from_normalized(t: f32) -> Self {
        let clamped = t.clamp(0.0, 1.0);
        let span = f32::from(Self::MAX_LEVEL - Self::MIN_LEVEL);
        let lvl = Self::MIN_LEVEL + (clamped * span).round() as u8;
        Self::new(lvl)
    }

    /// 矩形/椭圆/箭头/自由画笔线条物理宽度（`1.0..=20.0 px`）
    pub const fn stroke_px(self) -> f32 {
        self.0 as f32
    }

    /// 马赛克笔刷半径（严格线性覆盖 `5..=50 px`）
    pub const fn mosaic_radius_px(self) -> i32 {
        let idx = (self.0 - Self::MIN_LEVEL) as i32;
        let span = (Self::MAX_LEVEL - Self::MIN_LEVEL) as i32;
        5 + (idx * 45 + span / 2) / span
    }

    /// 与马赛克笔刷半径匹配的网格像素块边长（确保最小半径 5px 时网格中心绝不漏判）
    pub const fn mosaic_block_px(self) -> u32 {
        let b = (self.mosaic_radius_px() * 2) / 3;
        if b < 4 {
            4
        } else if b > 16 {
            16
        } else {
            b as u32
        }
    }

    /// 文字标注字号（`14.0..=52.0 px`，步长 2px，默认 20px）
    pub const fn font_size_px(self) -> f32 {
        12.0 + (self.0 as f32) * 2.0
    }

    /// 序号气泡半径（`10.0..=29.0 px`，默认 13px）
    pub const fn step_badge_radius_px(self) -> f32 {
        9.0 + (self.0 as f32)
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

    #[test]
    fn continuous_stroke_thickness_steps_clamps_and_roundtrips_slider_progress() {
        assert_eq!(StrokeThickness::DEFAULT.level(), 4);
        assert_eq!(StrokeThickness::new(0).level(), StrokeThickness::MIN_LEVEL);
        assert_eq!(StrokeThickness::new(99).level(), StrokeThickness::MAX_LEVEL);
        assert_eq!(StrokeThickness::new(1).step(-1).level(), 1);
        assert_eq!(StrokeThickness::new(20).step(1).level(), 20);
        assert_eq!(StrokeThickness::DEFAULT.step(2).level(), 6);

        assert_eq!(StrokeThickness::new(1).mosaic_radius_px(), 5);
        assert_eq!(StrokeThickness::new(20).mosaic_radius_px(), 50);
        assert!(StrokeThickness::new(1).mosaic_block_px() <= 5);

        for lvl in StrokeThickness::MIN_LEVEL..=StrokeThickness::MAX_LEVEL {
            let th = StrokeThickness::new(lvl);
            assert_eq!(StrokeThickness::from_normalized(th.normalized()), th);
            if lvl > StrokeThickness::MIN_LEVEL {
                let prev = StrokeThickness::new(lvl - 1);
                assert!(th.stroke_px() > prev.stroke_px());
                assert!(th.font_size_px() > prev.font_size_px());
                assert!(th.mosaic_radius_px() > prev.mosaic_radius_px());
                assert!(th.step_badge_radius_px() > prev.step_badge_radius_px());
            }
        }
    }
}
