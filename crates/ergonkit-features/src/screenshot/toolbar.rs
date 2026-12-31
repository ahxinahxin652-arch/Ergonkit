//! 截图选区悬浮纯图标工具栏交互控制器（复用共享 ToolbarLayout 与 Direct2D 矢量图标绘制器）
//!
//! @description 将截图遮罩内的工具栏布局、悬停提示（含多语言说明）与点击命中收敛为轻量包装，
//!              彻底消除与贴图工具栏的重复绘制代码
//! @author Ahxin
//! @date 2026-12-29

use ergonkit_core::common::{HotkeySpec, LocaleCatalog, MonitorInfo, PhysicalPoint, PhysicalRect};
use ergonkit_core::screenshot::{
    AnnotationEditor, StrokeThickness, ToolbarAction, ToolbarLayout, ToolbarMode,
};
use ergonkit_platform::win32::OverlayCanvas;
use ergonkit_ui::widgets::paint_annotation_toolbar;

/// 截图遮罩工具栏状态控制器
///
/// @description 持有最新计算的 `ToolbarLayout`、悬停项与滑块拖拽态，通过 `OverlayCanvas::with_offset_canvas2d` 复用共享图标渲染器
/// @author Ahxin
/// @date 2026-12-29
#[derive(Default)]
pub struct AnnotationToolbar {
    layout: Option<ToolbarLayout>,
    hovered: Option<ToolbarAction>,
    dragging_slider: bool,
}

impl AnnotationToolbar {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn is_dragging_slider(&self) -> bool {
        self.dragging_slider
    }

    /// 尝试在大小滑块上启动拖拽，命中则立即返回对应档位
    pub fn begin_slider_drag(&mut self, pt: PhysicalPoint) -> Option<StrokeThickness> {
        let th = self.layout.as_ref()?.size_slider_hit_virtual(pt)?;
        self.dragging_slider = true;
        self.hovered = Some(ToolbarAction::SelectThickness(th));
        Some(th)
    }

    /// 拖拽滑块期间根据当前光标 X 坐标连续计算最新档位
    pub fn update_slider_drag(&mut self, pt: PhysicalPoint) -> Option<StrokeThickness> {
        if !self.dragging_slider {
            return None;
        }
        let th = self.layout.as_ref()?.size_slider_drag_virtual_x(pt.x)?;
        self.hovered = Some(ToolbarAction::SelectThickness(th));
        Some(th)
    }

    /// 结束滑块拖拽，返回此前是否正处于拖拽态
    pub fn end_slider_drag(&mut self) -> bool {
        if self.dragging_slider {
            self.dragging_slider = false;
            true
        } else {
            false
        }
    }

    /// 判断虚拟桌面物理坐标是否落入主工具栏或调色子栏实体区域内
    pub fn contains_point(&self, pt: PhysicalPoint) -> bool {
        self.layout.as_ref().is_some_and(|l| l.contains_virtual(pt))
    }

    /// 更新悬停命中状态（含禁用按钮以展示悬浮多语言说明），返回是否发生视觉变化需要重绘
    pub fn update_hover(&mut self, pt: PhysicalPoint) -> bool {
        let next = self
            .layout
            .as_ref()
            .and_then(|l| l.hover_test_virtual(pt))
            .map(|(act, _)| act);
        if next != self.hovered {
            self.hovered = next;
            true
        } else {
            false
        }
    }

    /// 查询虚拟桌面物理坐标命中的可点击工具栏按钮动作
    pub fn hit_test(&self, pt: PhysicalPoint) -> Option<ToolbarAction> {
        self.layout.as_ref().and_then(|l| l.hit_test_virtual(pt))
    }

    /// 获取最近一次计算后的工具栏总虚拟包围盒（供底部微提示条自动避让防重叠）
    pub fn bounds_virtual(&self) -> Option<PhysicalRect> {
        self.layout.as_ref().map(|l| l.bounds_virtual)
    }

    /// 清空隐藏态下的布局缓存
    pub fn clear_layout(&mut self) {
        self.layout = None;
        self.hovered = None;
        self.dragging_slider = false;
    }

    /// 计算防出屏布局并通过共享 `paint_annotation_toolbar` 渲染纯图标工具栏与多语言悬浮说明（含贴图快捷键）
    pub fn paint(
        &mut self,
        canvas: &mut OverlayCanvas<'_>,
        selection: PhysicalRect,
        monitors: &[MonitorInfo],
        editor: &AnnotationEditor,
        locale: &LocaleCatalog,
        pin_hotkey: HotkeySpec,
    ) {
        let layout = ToolbarLayout::compute(
            ToolbarMode::Screenshot,
            selection,
            monitors,
            editor.active_tool(),
            editor.color_index(),
            editor.thickness(),
            editor.can_undo(),
            editor.can_redo(),
        );
        let origin = PhysicalPoint::new(layout.bounds_virtual.left, layout.bounds_virtual.top);
        let hovered = self.hovered;
        let dynamic_pin_tip = if hovered == Some(ToolbarAction::PinSelection) {
            ToolbarAction::PinSelection
                .tooltip_key(ToolbarMode::Screenshot)
                .map(|k| format!("{} ({})", locale.get(k), pin_hotkey.display_label()))
        } else {
            None
        };
        let tooltip_text = match dynamic_pin_tip.as_deref() {
            Some(s) => Some(s),
            None => hovered
                .and_then(|act| act.tooltip_key(ToolbarMode::Screenshot))
                .map(|k| locale.get(k)),
        };
        canvas.with_offset_canvas2d(origin, |c| {
            paint_annotation_toolbar(c, &layout, hovered, tooltip_text);
        });
        self.layout = Some(layout);
    }
}
