//! 截图选区、标注图元与贴图变换纯逻辑子域
//!
//! @description 提供多屏负坐标位图缓冲、HDR 色调映射、选区吸附与 8 控制柄缩放、7 类标注撤销重做栈及贴图缩放透明度状态机
//! @author Ahxin
//! @date 2026-12-28

pub mod annotation;
pub mod image_buffer;
pub mod pin_state;
pub mod selection;

pub use annotation::{
    compute_arrow_geometry, AnnotationItem, AnnotationTool, ArrowGeometry, StrokeThickness,
    UndoRedoStack, ANNOTATION_PALETTE,
};
pub use image_buffer::{f16_to_f32, tonemap_scrgb_to_srgb8, BgraImage, PixelRgb};
pub use pin_state::{
    PinTransformState, PIN_MAX_OPACITY_PCT, PIN_MAX_SCALE_PCT, PIN_MIN_OPACITY_PCT,
    PIN_MIN_SCALE_PCT,
};
pub use selection::{
    compute_magnifier_rect, compute_toolbar_rect, pick_smallest_containing_rect, ResizeHandle,
    SelectionHit, SelectionModel, SelectionPhase,
};
