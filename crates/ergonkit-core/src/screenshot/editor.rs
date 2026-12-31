//! 轻量标注编辑纯逻辑内核（AnnotationEditor）
//!
//! @description 统一封装截图遮罩与桌面贴图共享的 7 类标注绘制状态机、撤销重做、文字输入与马赛克版本追踪，完全零 unsafe
//! @author Ahxin
//! @date 2026-12-29

use crate::common::{PhysicalPoint, PhysicalRect};

use super::annotation::{
    AnnotationItem, AnnotationTool, StrokeThickness, UndoRedoStack, ANNOTATION_PALETTE,
};
use super::image_buffer::{BgraImage, PixelRgb};

/// 正在绘制中的临时标注草稿
///
/// @description 在指针抬起或文字回车提交前用于实时渲染预览，坐标语义由调用方画布约定
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnotationDraft {
    Shape {
        tool: AnnotationTool,
        start: PhysicalPoint,
        current: PhysicalPoint,
    },
    Stroke {
        tool: AnnotationTool,
        points: Vec<PhysicalPoint>,
    },
    TextInput {
        anchor: PhysicalPoint,
        buffer: String,
    },
}

/// 跨场景共享的标注编辑内核
///
/// @description 截图模式下运行于虚拟桌面物理坐标系，贴图模式下运行于原图 1:1 像素坐标系；
///              内置单调递增 `mosaic_revision` 精确驱动马赛克预览位图缓存失效
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone)]
pub struct AnnotationEditor {
    annotations: UndoRedoStack,
    active_tool: Option<AnnotationTool>,
    color_index: usize,
    thickness: StrokeThickness,
    draft: Option<AnnotationDraft>,
    mosaic_revision: u64,
}

impl Default for AnnotationEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotationEditor {
    pub fn new() -> Self {
        Self {
            annotations: UndoRedoStack::new(),
            active_tool: None,
            color_index: 0,
            thickness: StrokeThickness::DEFAULT,
            draft: None,
            mosaic_revision: 0,
        }
    }

    pub fn items(&self) -> &[AnnotationItem] {
        self.annotations.items()
    }

    pub fn is_empty(&self) -> bool {
        self.annotations.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        self.annotations.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.annotations.can_redo()
    }

    pub const fn active_tool(&self) -> Option<AnnotationTool> {
        self.active_tool
    }

    pub fn set_active_tool(&mut self, tool: Option<AnnotationTool>) {
        self.active_tool = tool;
    }

    /// 切换激活工具（再次点击同一工具则取消选中，回到移动/选区态）
    pub fn toggle_tool(&mut self, tool: AnnotationTool) {
        if self.active_tool == Some(tool) {
            self.active_tool = None;
        } else {
            self.active_tool = Some(tool);
        }
    }

    pub const fn color_index(&self) -> usize {
        self.color_index
    }

    pub fn set_color_index(&mut self, idx: usize) {
        self.color_index = idx.min(ANNOTATION_PALETTE.len().saturating_sub(1));
    }

    pub fn current_color(&self) -> PixelRgb {
        ANNOTATION_PALETTE
            .get(self.color_index)
            .copied()
            .unwrap_or(ANNOTATION_PALETTE[0])
    }

    pub const fn thickness(&self) -> StrokeThickness {
        self.thickness
    }

    pub fn set_thickness(&mut self, thickness: StrokeThickness) {
        self.thickness = thickness;
    }

    /// 按相对步进微调画笔/字号大小（如左右方向键 `-1` / `+1`），返回是否发生变化
    pub fn adjust_thickness(&mut self, delta: i8) -> bool {
        let next = self.thickness.step(delta);
        if next != self.thickness {
            self.thickness = next;
            true
        } else {
            false
        }
    }

    pub fn is_text_editing(&self) -> bool {
        matches!(self.draft, Some(AnnotationDraft::TextInput { .. }))
    }

    pub fn is_drawing_pointer(&self) -> bool {
        matches!(
            self.draft,
            Some(AnnotationDraft::Shape { .. } | AnnotationDraft::Stroke { .. })
        )
    }

    pub const fn mosaic_revision(&self) -> u64 {
        self.mosaic_revision
    }

    pub fn has_committed_mosaic(&self) -> bool {
        self.annotations
            .items()
            .iter()
            .any(|i| matches!(i, AnnotationItem::Mosaic { .. }))
    }

    pub fn has_draft_mosaic(&self) -> bool {
        matches!(
            self.draft,
            Some(AnnotationDraft::Stroke {
                tool: AnnotationTool::Mosaic,
                ..
            })
        )
    }

    /// 撤销最近一条标注（若撤销对象为马赛克则递增 `mosaic_revision`）
    pub fn undo(&mut self) -> bool {
        let was_mosaic = matches!(
            self.annotations.items().last(),
            Some(AnnotationItem::Mosaic { .. })
        );
        if self.annotations.undo() {
            if was_mosaic {
                self.mosaic_revision = self.mosaic_revision.wrapping_add(1);
            }
            true
        } else {
            false
        }
    }

    /// 重做最近一条撤销的标注（若重做对象为马赛克则递增 `mosaic_revision`）
    pub fn redo(&mut self) -> bool {
        if self.annotations.redo() {
            if matches!(
                self.annotations.items().last(),
                Some(AnnotationItem::Mosaic { .. })
            ) {
                self.mosaic_revision = self.mosaic_revision.wrapping_add(1);
            }
            true
        } else {
            false
        }
    }

    /// 清空全部已提交标注与草稿
    pub fn clear(&mut self) {
        let had_mosaic = self.has_committed_mosaic() || self.has_draft_mosaic();
        self.draft = None;
        self.annotations.clear();
        if had_mosaic {
            self.mosaic_revision = self.mosaic_revision.wrapping_add(1);
        }
    }

    /// 指针按下：根据当前激活工具启动形状/画笔/马赛克/文字输入，或直接落点序号气泡
    pub fn begin_pointer(&mut self, pt: PhysicalPoint, scale: f32) -> bool {
        let Some(tool) = self.active_tool else {
            return false;
        };
        let s = scale.max(0.5);
        self.commit_text_draft(s);

        match tool {
            AnnotationTool::Rect | AnnotationTool::Ellipse | AnnotationTool::Arrow => {
                self.draft = Some(AnnotationDraft::Shape {
                    tool,
                    start: pt,
                    current: pt,
                });
            }
            AnnotationTool::Freehand | AnnotationTool::Mosaic => {
                self.draft = Some(AnnotationDraft::Stroke {
                    tool,
                    points: vec![pt],
                });
            }
            AnnotationTool::StepBadge => {
                let number = self.annotations.next_step_number();
                self.annotations.push(AnnotationItem::StepBadge {
                    center: pt,
                    number,
                    color: self.current_color(),
                    radius_px: self.thickness.step_badge_radius_px() * s,
                });
            }
            AnnotationTool::Text => {
                self.draft = Some(AnnotationDraft::TextInput {
                    anchor: pt,
                    buffer: String::new(),
                });
            }
        }
        true
    }

    /// 指针拖拽更新当前形状终点或自由笔/马赛克轨迹点（按曼哈顿距离 2px 降噪采样）
    pub fn update_pointer(&mut self, pt: PhysicalPoint) -> bool {
        let Some(ref mut draft) = self.draft else {
            return false;
        };
        match draft {
            AnnotationDraft::Shape { current, .. } => {
                if *current != pt {
                    *current = pt;
                    return true;
                }
                false
            }
            AnnotationDraft::Stroke { points, .. } => {
                let should_push = points.last().is_none_or(|last| {
                    (last.x - pt.x).abs() + (last.y - pt.y).abs() >= 2
                });
                if should_push {
                    points.push(pt);
                    return true;
                }
                false
            }
            AnnotationDraft::TextInput { .. } => false,
        }
    }

    /// 指针抬起提交当前形状/轨迹草稿至撤销栈（过小拖拽自动忽略防止误点杂斑）
    pub fn end_pointer(&mut self, scale: f32) -> bool {
        if !self.is_drawing_pointer() {
            return false;
        }
        let item_opt = self.current_draft_item(scale);
        self.draft = None;
        if let Some(item) = item_opt {
            let valid = match &item {
                AnnotationItem::Rect { rect, .. } | AnnotationItem::Ellipse { rect, .. } => {
                    rect.width() >= 3 && rect.height() >= 3
                }
                AnnotationItem::Arrow { start, end, .. } => {
                    (start.x - end.x).abs() + (start.y - end.y).abs() >= 4
                }
                AnnotationItem::Freehand { points, .. } => points.len() >= 2,
                AnnotationItem::Mosaic { points, .. } => !points.is_empty(),
                _ => true,
            };
            if valid {
                let is_mosaic = matches!(item, AnnotationItem::Mosaic { .. });
                self.annotations.push(item);
                if is_mosaic {
                    self.mosaic_revision = self.mosaic_revision.wrapping_add(1);
                }
            }
        }
        true
    }

    /// 提交当前正在输入的文字草稿（空白文本自动丢弃）
    pub fn commit_text_draft(&mut self, scale: f32) -> bool {
        if let Some(AnnotationDraft::TextInput { anchor, buffer }) = self.draft.take() {
            let trimmed = buffer.trim();
            if !trimmed.is_empty() {
                let s = scale.max(0.5);
                self.annotations.push(AnnotationItem::Text {
                    anchor,
                    text: trimmed.to_string(),
                    color: self.current_color(),
                    font_size_px: self.thickness.font_size_px() * s,
                });
            }
            return true;
        }
        false
    }

    /// 放弃当前正在输入的文字草稿
    pub fn cancel_text_draft(&mut self) -> bool {
        if self.is_text_editing() {
            self.draft = None;
            true
        } else {
            false
        }
    }

    /// 向激活的文字输入框追加非控制字符
    pub fn push_text_char(&mut self, ch: char) -> bool {
        if let Some(AnnotationDraft::TextInput { ref mut buffer, .. }) = self.draft {
            if !ch.is_control() {
                buffer.push(ch);
                return true;
            }
        }
        false
    }

    /// 从激活的文字输入框删除最后一个字符
    pub fn backspace_text(&mut self) -> bool {
        if let Some(AnnotationDraft::TextInput { ref mut buffer, .. }) = self.draft {
            buffer.pop();
            return true;
        }
        false
    }

    /// 生成当前正在绘制中的草稿图元（用于实时预览渲染）
    pub fn current_draft_item(&self, scale: f32) -> Option<AnnotationItem> {
        let color = self.current_color();
        let s = scale.max(0.5);
        let stroke_px = self.thickness.stroke_px() * s;

        match self.draft.as_ref()? {
            AnnotationDraft::Shape {
                tool,
                start,
                current,
            } => {
                let rect = PhysicalRect::new(
                    start.x.min(current.x),
                    start.y.min(current.y),
                    start.x.max(current.x),
                    start.y.max(current.y),
                );
                match tool {
                    AnnotationTool::Rect => Some(AnnotationItem::Rect {
                        rect,
                        color,
                        stroke_px,
                    }),
                    AnnotationTool::Ellipse => Some(AnnotationItem::Ellipse {
                        rect,
                        color,
                        stroke_px,
                    }),
                    AnnotationTool::Arrow => Some(AnnotationItem::Arrow {
                        start: *start,
                        end: *current,
                        color,
                        stroke_px,
                    }),
                    _ => None,
                }
            }
            AnnotationDraft::Stroke { tool, points } => match tool {
                AnnotationTool::Freehand => Some(AnnotationItem::Freehand {
                    points: points.clone(),
                    color,
                    stroke_px,
                }),
                AnnotationTool::Mosaic => Some(AnnotationItem::Mosaic {
                    points: points.clone(),
                    brush_radius_px: (self.thickness.mosaic_radius_px() as f32 * s).round() as i32,
                    block_px: (self.thickness.mosaic_block_px() as f32 * s)
                        .round()
                        .max(4.0) as u32,
                }),
                _ => None,
            },
            AnnotationDraft::TextInput { anchor, buffer } => Some(AnnotationItem::Text {
                anchor: *anchor,
                text: format!("{buffer}|"),
                color,
                font_size_px: self.thickness.font_size_px() * s,
            }),
        }
    }

    /// 在指定裁剪底图上应用全部已提交及草稿马赛克笔画，供遮罩与贴图实时预览复用
    pub fn build_mosaic_image(
        &self,
        base: &BgraImage,
        clip_rect: PhysicalRect,
        scale: f32,
    ) -> Option<BgraImage> {
        let draft = self.current_draft_item(scale);
        let has_draft_mosaic = matches!(draft, Some(AnnotationItem::Mosaic { .. }));
        if !self.has_committed_mosaic() && !has_draft_mosaic {
            return None;
        }

        let mut sub = base.crop_virtual(clip_rect)?;
        for item in self.annotations.items() {
            if let AnnotationItem::Mosaic {
                points,
                brush_radius_px,
                block_px,
            } = item
            {
                sub.apply_mosaic_stroke(points, *brush_radius_px, *block_px);
            }
        }
        if let Some(AnnotationItem::Mosaic {
            points,
            brush_radius_px,
            block_px,
        }) = draft
        {
            sub.apply_mosaic_stroke(&points, brush_radius_px, block_px);
        }
        Some(sub)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn editor_handles_shapes_steps_text_and_mosaic_revision() {
        let mut ed = AnnotationEditor::new();
        assert_eq!(ed.mosaic_revision(), 0);

        // 1. 绘制矩形
        ed.toggle_tool(AnnotationTool::Rect);
        assert!(ed.begin_pointer(PhysicalPoint::new(10, 10), 1.0));
        assert!(ed.update_pointer(PhysicalPoint::new(80, 60)));
        assert!(ed.end_pointer(1.0));
        assert_eq!(ed.items().len(), 1);
        assert_eq!(ed.mosaic_revision(), 0);

        // 2. 绘制马赛克并验证撤销/重做均推进 mosaic_revision（避免旧计数碰撞缓存失效 bug）
        ed.set_active_tool(Some(AnnotationTool::Mosaic));
        assert!(ed.begin_pointer(PhysicalPoint::new(20, 20), 1.0));
        assert!(ed.update_pointer(PhysicalPoint::new(40, 40)));
        assert!(ed.end_pointer(1.0));
        let rev1 = ed.mosaic_revision();
        assert!(rev1 > 0);

        assert!(ed.undo());
        let rev2 = ed.mosaic_revision();
        assert!(rev2 > rev1);

        // 再画一条新马赛克，即使总数仍为 1，revision 严格大于 rev1
        assert!(ed.begin_pointer(PhysicalPoint::new(50, 50), 1.0));
        assert!(ed.end_pointer(1.0));
        assert!(ed.mosaic_revision() > rev2);

        // 3. 文字输入与提交
        ed.set_active_tool(Some(AnnotationTool::Text));
        assert!(ed.begin_pointer(PhysicalPoint::new(30, 30), 1.5));
        assert!(ed.is_text_editing());
        assert!(ed.push_text_char('H'));
        assert!(ed.push_text_char('i'));
        assert!(ed.push_text_char('!'));
        assert!(ed.backspace_text());
        assert!(ed.commit_text_draft(1.5));
        assert!(!ed.is_text_editing());
        assert!(matches!(
            ed.items().last(),
            Some(AnnotationItem::Text { text, .. }) if text == "Hi"
        ));
    }
}
