//! 截图选区、标注图元与贴图变换纯逻辑子域
//!
//! @description 提供多屏负坐标位图缓冲、HDR 色调映射、普通/快速截图模式、选区吸附与 8 控制柄缩放、
//!              共享标注编辑内核、共享工具栏布局模型及贴图缩放透明度状态机
//! @author Ahxin
//! @date 2026-12-29

pub mod annotation;
pub mod compact_image;
pub mod editor;
pub mod image_buffer;
pub mod pin_group;
pub mod pin_state;
pub mod selection;
pub mod toolbar_model;

/// 截图会话交互模式
///
/// @description 区分普通截图（框选后允许标注/保存/贴图）与快速截图（框选完成即自动复制退出，便于下次快速贴图）
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptureMode {
    /// 普通截图：锁定选区后显示工具栏，支持微调、标注、贴图、保存与复制
    #[default]
    Normal,
    /// 快速截图：选定区域松手或单击吸附窗口后直接复制到剪贴板并立即关闭遮罩
    Quick,
}

pub use annotation::{
    compute_arrow_geometry, AnnotationItem, AnnotationTool, ArrowGeometry, StrokeThickness,
    UndoRedoStack, ANNOTATION_PALETTE,
};
pub use compact_image::CompactBgraImage;
pub use editor::{AnnotationDraft, AnnotationEditor};
pub use image_buffer::{
    f16_to_f32, tonemap_scrgb_to_srgb8, BgraImage, PixelRgb, ScRgbF16ToSrgbLut,
};
pub use pin_group::{
    format_gallery_hud_label, is_safe_group_id, PinGroupIndex, PinGroupItem, PinGroupManifest,
    PinGroupMeta, PinGroupRegistry, PinGroupSummary, DEFAULT_GROUP_ID,
    INITIAL_PRESET_GROUP_COUNT, MAX_GROUP_NAME_CHARS, MAX_PERSISTED_GROUPS,
    PIN_GROUP_MANIFEST_VERSION,
};
pub use pin_state::{
    clamp_pin_move_to_monitors, compute_pin_canvas_insets, compute_pin_shadow_insets,
    compute_pin_viewport, HudTickOutput, PinKeyMoveState, PinMoveDirection, PinShadowInsets,
    PinTransformState, PinZoomOutcome, ZoomHudState, PIN_DIR_DOWN, PIN_DIR_LEFT, PIN_DIR_RIGHT,
    PIN_DIR_UP, PIN_HUD_FADE_MS, PIN_HUD_HOLD_MS, PIN_HW_MAX_EDGE_PX, PIN_KEY_HOLD_DELAY_MS,
    PIN_KEY_MAX_SPEED_PX_PER_S, PIN_KEY_MIN_SPEED_PX_PER_S, PIN_KEY_RAMP_MS,
    PIN_KEY_SHIFT_STEP_PX, PIN_KEY_TAP_STEP_PX, PIN_MAX_OPACITY_PCT, PIN_MAX_SCALE_PCT,
    PIN_MIN_OPACITY_PCT, PIN_MIN_SCALE_PCT, PIN_MIN_VISIBLE_PX, PIN_SHADOW_BOTTOM_PX,
    PIN_SHADOW_SIDE_PX, PIN_SHADOW_TOP_PX, PIN_ZOOM_STEP_PCT,
};
pub use selection::{
    compute_magnifier_rect, compute_toolbar_rect, is_visually_coherent_subrect,
    pick_smallest_containing_rect, pick_z_ordered_snap_rect, refine_layered_window_bounds,
    refine_window_frame_bounds, ResizeHandle, SelectionHit, SelectionModel, SelectionPhase,
    WindowSnapNode,
};
pub use toolbar_model::{
    ToolbarAction, ToolbarButtonSpec, ToolbarColorSpec, ToolbarLayout, ToolbarMode,
    ToolbarSeparator, ToolbarSizeSliderSpec,
};
