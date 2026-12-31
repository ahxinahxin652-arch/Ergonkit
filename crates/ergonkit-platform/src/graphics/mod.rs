//! Direct2D / DXGI / GDI / WIC / 剪贴板 / UIA 图形子域导出
//!
//! @description 对上层暴露极速抓屏、窗口与异步 UIA 探测、剪贴板双格式读写、标注离屏合成及纯 Safe 的 2D 矢量画布接口
//! @author Ahxin
//! @date 2026-12-28

pub mod capture_dxgi;
pub mod capture_gdi;
pub mod clipboard_io;
pub mod composer;
pub mod d2d;
pub mod dcomp_shared;
pub mod window_probe;

pub use capture_dxgi::{capture_virtual_desktop, CaptureOutcome};
pub use capture_gdi::{capture_monitors_gdi, capture_virtual_desktop_gdi};
pub use clipboard_io::{
    clipboard_sequence_number, decode_png_bytes, encode_png_bytes, encode_region_png_bytes,
    prompt_and_save_png, prompt_and_save_region_png, read_image_from_clipboard, read_png_file,
    write_image_to_clipboard, write_image_to_clipboard_returning_png, write_region_to_clipboard,
    write_region_to_clipboard_returning_png, write_text_to_clipboard,
};
pub use composer::{compose_annotated_image, compose_selection_image};
pub(crate) use composer::draw_annotation_item_on_rt;
pub use d2d::{Canvas2D, ColorRgba, D2dWindowSurface, FontWeight, TextAlign, TextStyle};
pub use dcomp_shared::{bind_swap_chain_target, shared_dcomp_active_refs, SharedDCompLease};
pub use window_probe::{
    current_cursor_position, snapshot_visible_window_bounds, snapshot_visible_window_hierarchy,
    AsyncUiaProber,
};
