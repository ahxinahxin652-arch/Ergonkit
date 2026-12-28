//! 极速截图会话控制器与全虚拟桌面交互视图
//!
//! @description 串联 DXGI/GDI 极速抓屏、窗口快扫与异步 UIA 子控件吸附、11x11 像素放大镜取色、
//!              8 控制柄选区调整、7 类标注工具（含实时马赛克预览与中英文文字输入）、CF_DIBV5+PNG 剪贴板直发、PNG 存盘与原位转贴图
//! @author Ahxin
//! @date 2026-12-28

use std::cell::RefCell;
use std::rc::Rc;

use ergonkit_core::common::{
    dpi_scale, Clock, LogDomain, LogLevel, MonitorInfo, PhysicalPoint, PhysicalRect, PhysicalSize,
    STANDARD_DPI,
};
use ergonkit_core::screenshot::{
    compute_magnifier_rect, AnnotationItem, AnnotationTool, BgraImage, PixelRgb, ResizeHandle,
    SelectionHit, SelectionModel, SelectionPhase, StrokeThickness, UndoRedoStack,
    ANNOTATION_PALETTE,
};
use ergonkit_platform::diagnostics::{sample_resource_health, AsyncLogger};
use ergonkit_platform::graphics::{
    capture_virtual_desktop, compose_selection_image, prompt_and_save_png,
    snapshot_visible_window_bounds, write_image_to_clipboard, write_text_to_clipboard, ColorRgba,
    FontWeight, TextAlign, TextStyle,
};
use ergonkit_platform::win32::{
    create_screenshot_overlay_window, enumerate_monitors, AsyncUiaProber, KeyModifiers,
    OverlayCanvas, OverlayCursor, OverlayResponse, OverlayWindowDelegate, OverlayWindowHandle,
    SystemClock,
};

use super::pin_manager::PinWindowManager;
use super::toolbar::{pixel_to_rgba, AnnotationToolbar, ToolbarAction};

const VK_BACK: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_C: u32 = 0x43;
const VK_S: u32 = 0x53;
const VK_Y: u32 = 0x59;
const VK_Z: u32 = 0x5A;
const VK_F3: u32 = 0x72;

/// 极速截图会话总协调器（单例防重入）
///
/// @description 保证同一时刻至多存在一个冻结遮罩会话；截图退出即彻底释放全屏位图并核验内存回落
/// @author Ahxin
/// @date 2026-12-28
pub struct ScreenshotCoordinator {
    active_overlay: Rc<RefCell<Option<OverlayWindowHandle>>>,
    pin_manager: Rc<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
}

impl ScreenshotCoordinator {
    pub fn new(pin_manager: Rc<RefCell<PinWindowManager>>, logger: AsyncLogger) -> Self {
        Self {
            active_overlay: Rc::new(RefCell::new(None)),
            pin_manager,
            logger,
        }
    }

    pub fn is_session_active(&self) -> bool {
        self.active_overlay.borrow().is_some()
    }

    pub fn pin_manager(&self) -> &Rc<RefCell<PinWindowManager>> {
        &self.pin_manager
    }

    /// 发起一次全虚拟桌面极速抓屏并拉起冻结选区遮罩（已有活跃会话时自动忽略重入）
    pub fn start_capture(&self, smart_window_snap: bool) {
        if self.is_session_active() {
            return;
        }

        let monitors = enumerate_monitors();
        let window_candidates = if smart_window_snap {
            snapshot_visible_window_bounds(None)
        } else {
            Vec::new()
        };

        let outcome = match capture_virtual_desktop(&monitors, &self.logger) {
            Ok(o) => o,
            Err(e) => {
                self.logger.log(
                    LogLevel::Error,
                    LogDomain::Capture,
                    &format!("capture_failed err={e}"),
                );
                return;
            }
        };

        let active_slot = Rc::clone(&self.active_overlay);
        let view = Box::new(ScreenshotOverlayView::new(
            outcome.image.clone(),
            monitors,
            window_candidates,
            smart_window_snap,
            Rc::clone(&self.pin_manager),
            Rc::clone(&active_slot),
            self.logger.clone(),
        ));

        match create_screenshot_overlay_window(&outcome.image, smart_window_snap, view) {
            Ok(handle) => {
                *active_slot.borrow_mut() = Some(handle);
            }
            Err(e) => {
                self.logger.log(
                    LogLevel::Error,
                    LogDomain::Capture,
                    &format!("overlay_create_failed err={e}"),
                );
            }
        }
    }

    /// 响应 F3 贴图热键：若当前没有处于截图遮罩态，则直接从剪贴板创建桌面贴图
    pub fn trigger_pin_from_clipboard(&self) {
        if self.is_session_active() {
            return;
        }
        let monitors = enumerate_monitors();
        if let Err(e) = PinWindowManager::create_pin_from_clipboard(&self.pin_manager, &monitors) {
            self.logger.log(
                LogLevel::Warn,
                LogDomain::Pin,
                &format!("pin_from_clipboard_skipped err={e}"),
            );
        }
    }

    /// 优雅退出前关闭所有活跃遮罩与桌面贴图
    pub fn shutdown_all(&self) {
        if let Some(ov) = self.active_overlay.borrow().as_ref() {
            ov.close();
        }
        self.pin_manager.borrow().close_all();
    }
}

enum DrawingDraft {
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

struct ScreenshotOverlayView {
    frozen: BgraImage,
    monitors: Vec<MonitorInfo>,
    base_window_candidates: Vec<PhysicalRect>,
    uia_prober: Option<AsyncUiaProber>,
    latest_uia_rect: Option<PhysicalRect>,
    selection: SelectionModel,
    toolbar: AnnotationToolbar,
    annotations: UndoRedoStack,
    active_tool: Option<AnnotationTool>,
    color_index: usize,
    thickness: StrokeThickness,
    draft: Option<DrawingDraft>,
    adjusting_selection: bool,
    cached_mosaic_preview: Option<(PhysicalRect, usize, BgraImage)>,
    cursor_virtual: PhysicalPoint,
    copied_hex_toast: Option<String>,
    smart_snap: bool,
    pin_manager: Rc<RefCell<PinWindowManager>>,
    active_slot: Rc<RefCell<Option<OverlayWindowHandle>>>,
    logger: AsyncLogger,
}

impl ScreenshotOverlayView {
    fn new(
        frozen: BgraImage,
        monitors: Vec<MonitorInfo>,
        base_window_candidates: Vec<PhysicalRect>,
        smart_snap: bool,
        pin_manager: Rc<RefCell<PinWindowManager>>,
        active_slot: Rc<RefCell<Option<OverlayWindowHandle>>>,
        logger: AsyncLogger,
    ) -> Self {
        let vbounds = frozen.bounds();
        let init_pt = PhysicalPoint::new(
            vbounds.left + vbounds.width() / 2,
            vbounds.top + vbounds.height() / 2,
        );
        Self {
            frozen,
            monitors,
            base_window_candidates,
            uia_prober: None,
            latest_uia_rect: None,
            selection: SelectionModel::new(vbounds),
            toolbar: AnnotationToolbar::new(),
            annotations: UndoRedoStack::new(),
            active_tool: None,
            color_index: 0,
            thickness: StrokeThickness::Medium,
            draft: None,
            adjusting_selection: false,
            cached_mosaic_preview: None,
            cursor_virtual: init_pt,
            copied_hex_toast: None,
            smart_snap,
            pin_manager,
            active_slot,
            logger,
        }
    }

    fn current_color(&self) -> PixelRgb {
        ANNOTATION_PALETTE
            .get(self.color_index)
            .copied()
            .unwrap_or(ANNOTATION_PALETTE[0])
    }

    fn monitor_at(&self, pt: PhysicalPoint) -> Option<&MonitorInfo> {
        self.monitors
            .iter()
            .find(|m| m.bounds.contains(pt))
            .or_else(|| self.monitors.iter().find(|m| m.is_primary))
            .or_else(|| self.monitors.first())
    }

    fn scale_at(&self, pt: PhysicalPoint) -> f32 {
        let dpi = self.monitor_at(pt).map_or(STANDARD_DPI, |m| m.dpi);
        dpi_scale(dpi)
    }

    fn handle_radius_at(&self, pt: PhysicalPoint) -> i32 {
        (6.0 * self.scale_at(pt)).round() as i32
    }

    fn refresh_hover_candidates(&mut self) {
        if !self.smart_snap || self.selection.phase() != SelectionPhase::HoveringCandidate {
            return;
        }
        if let Some(uia_rect) = self.latest_uia_rect {
            let mut combined = Vec::with_capacity(self.base_window_candidates.len() + 1);
            combined.push(uia_rect);
            combined.extend_from_slice(&self.base_window_candidates);
            self.selection.update_hover(&combined, self.cursor_virtual);
        } else {
            self.selection
                .update_hover(&self.base_window_candidates, self.cursor_virtual);
        }
    }

    fn commit_text_draft_if_any(&mut self) {
        if let Some(DrawingDraft::TextInput { anchor, buffer }) = self.draft.take() {
            let trimmed = buffer.trim();
            if !trimmed.is_empty() {
                let s = self.scale_at(anchor);
                self.annotations.push(AnnotationItem::Text {
                    anchor,
                    text: trimmed.to_string(),
                    color: self.current_color(),
                    font_size_px: self.thickness.font_size_px() * s,
                });
            }
        }
    }

    fn current_draft_item(&self) -> Option<AnnotationItem> {
        let color = self.current_color();
        let s = self.scale_at(self.cursor_virtual);
        let stroke_px = self.thickness.stroke_px() * s;

        match self.draft.as_ref()? {
            DrawingDraft::Shape {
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
            DrawingDraft::Stroke { tool, points } => match tool {
                AnnotationTool::Freehand => Some(AnnotationItem::Freehand {
                    points: points.clone(),
                    color,
                    stroke_px,
                }),
                AnnotationTool::Mosaic => Some(AnnotationItem::Mosaic {
                    points: points.clone(),
                    brush_radius_px: (self.thickness.mosaic_radius_px() as f32 * s).round() as i32,
                    block_px: (10.0 * s).round().max(6.0) as u32,
                }),
                _ => None,
            },
            DrawingDraft::TextInput { anchor, buffer } => Some(AnnotationItem::Text {
                anchor: *anchor,
                text: format!("{buffer}|"),
                color,
                font_size_px: self.thickness.font_size_px() * s,
            }),
        }
    }

    fn finish_and_copy_clipboard(&mut self) -> OverlayResponse {
        self.commit_text_draft_if_any();
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        match compose_selection_image(&self.frozen, sel, self.annotations.items()) {
            Ok(img) => {
                if let Err(e) = write_image_to_clipboard(None, &img) {
                    self.logger.log(
                        LogLevel::Error,
                        LogDomain::Capture,
                        &format!("clipboard_write_failed err={e}"),
                    );
                    return OverlayResponse::Repaint;
                }
                self.logger.log(
                    LogLevel::Info,
                    LogDomain::Capture,
                    &format!(
                        "copied_to_clipboard size={}x{} annotations={}",
                        img.width,
                        img.height,
                        self.annotations.items().len()
                    ),
                );
                OverlayResponse::CloseSession
            }
            Err(e) => {
                self.logger.log(
                    LogLevel::Error,
                    LogDomain::Capture,
                    &format!("compose_failed err={e}"),
                );
                OverlayResponse::Repaint
            }
        }
    }

    fn finish_and_pin_selection(&mut self) -> OverlayResponse {
        self.commit_text_draft_if_any();
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        match compose_selection_image(&self.frozen, sel, self.annotations.items()) {
            Ok(img) => {
                let origin = PhysicalPoint::new(sel.left, sel.top);
                if let Err(e) = PinWindowManager::create_pin_at(&self.pin_manager, img, origin) {
                    self.logger.log(
                        LogLevel::Error,
                        LogDomain::Pin,
                        &format!("pin_selection_failed err={e}"),
                    );
                    return OverlayResponse::Repaint;
                }
                OverlayResponse::CloseSession
            }
            Err(e) => {
                self.logger.log(
                    LogLevel::Error,
                    LogDomain::Pin,
                    &format!("compose_for_pin_failed err={e}"),
                );
                OverlayResponse::Repaint
            }
        }
    }

    fn finish_and_save_png(&mut self) -> OverlayResponse {
        self.commit_text_draft_if_any();
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        let Ok(img) = compose_selection_image(&self.frozen, sel, self.annotations.items()) else {
            return OverlayResponse::Repaint;
        };
        let stamp = SystemClock::new().local_datetime().format_file_stamp();
        let default_name = format!("Ergonkit_{stamp}.png");
        match prompt_and_save_png(None, &default_name, &img) {
            Ok(Some(saved_path)) => {
                self.logger.log(
                    LogLevel::Info,
                    LogDomain::Capture,
                    &format!("saved_png path={}", saved_path.display()),
                );
                OverlayResponse::CloseSession
            }
            Ok(None) => OverlayResponse::Repaint,
            Err(e) => {
                self.logger.log(
                    LogLevel::Error,
                    LogDomain::Capture,
                    &format!("save_png_failed err={e}"),
                );
                OverlayResponse::Repaint
            }
        }
    }

    fn execute_toolbar_action(&mut self, action: ToolbarAction) -> OverlayResponse {
        self.commit_text_draft_if_any();
        match action {
            ToolbarAction::SelectTool(tool) => {
                if self.active_tool == Some(tool) {
                    self.active_tool = None;
                } else {
                    self.active_tool = Some(tool);
                }
                OverlayResponse::Repaint
            }
            ToolbarAction::SelectColor(idx) => {
                self.color_index = idx.min(ANNOTATION_PALETTE.len() - 1);
                OverlayResponse::Repaint
            }
            ToolbarAction::SelectThickness(th) => {
                self.thickness = th;
                OverlayResponse::Repaint
            }
            ToolbarAction::Undo => {
                if self.annotations.undo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            ToolbarAction::Redo => {
                if self.annotations.redo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            ToolbarAction::PinSelection => self.finish_and_pin_selection(),
            ToolbarAction::SavePng => self.finish_and_save_png(),
            ToolbarAction::Cancel => OverlayResponse::CloseSession,
            ToolbarAction::FinishCopy => self.finish_and_copy_clipboard(),
        }
    }

    fn resolve_cursor(&self, pt: PhysicalPoint) -> OverlayCursor {
        if self.toolbar.contains_point(pt) {
            return OverlayCursor::Hand;
        }
        if self.selection.phase() != SelectionPhase::Locked {
            return OverlayCursor::Cross;
        }
        let r = self.handle_radius_at(pt);
        match self.selection.hit_test(pt, r) {
            SelectionHit::Handle(h) => match h {
                ResizeHandle::TopLeft | ResizeHandle::BottomRight => OverlayCursor::SizeNWSE,
                ResizeHandle::TopRight | ResizeHandle::BottomLeft => OverlayCursor::SizeNESW,
                ResizeHandle::Left | ResizeHandle::Right => OverlayCursor::SizeWE,
                ResizeHandle::Top | ResizeHandle::Bottom => OverlayCursor::SizeNS,
            },
            SelectionHit::InsideBody => match self.active_tool {
                None => OverlayCursor::SizeAll,
                Some(AnnotationTool::Text) => OverlayCursor::IBeam,
                Some(_) => OverlayCursor::Cross,
            },
            SelectionHit::Outside => OverlayCursor::Arrow,
        }
    }

    fn ensure_mosaic_preview(&mut self, sel: PhysicalRect, draft: Option<&AnnotationItem>) {
        let committed_mosaics = self
            .annotations
            .items()
            .iter()
            .filter(|i| matches!(i, AnnotationItem::Mosaic { .. }))
            .count();
        let has_draft_mosaic = matches!(draft, Some(AnnotationItem::Mosaic { .. }));
        if committed_mosaics == 0 && !has_draft_mosaic {
            self.cached_mosaic_preview = None;
            return;
        }

        if !has_draft_mosaic {
            if let Some((cached_rect, cached_cnt, _)) = self.cached_mosaic_preview.as_ref() {
                if *cached_rect == sel && *cached_cnt == committed_mosaics {
                    return;
                }
            }
        }

        if let Some(mut sub) = self.frozen.crop_virtual(sel) {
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
                sub.apply_mosaic_stroke(points, *brush_radius_px, *block_px);
            }
            let cache_cnt = if has_draft_mosaic {
                usize::MAX
            } else {
                committed_mosaics
            };
            self.cached_mosaic_preview = Some((sel, cache_cnt, sub));
        }
    }

    fn paint_magnifier(&self, canvas: &mut OverlayCanvas<'_>) {
        let pt = self.cursor_virtual;
        let s = self.scale_at(pt);
        let mon_bounds = self.monitor_at(pt).map_or(self.frozen.bounds(), |m| m.bounds);
        let box_w = (152.0 * s).round() as u32;
        let box_h = (178.0 * s).round() as u32;
        let rect = compute_magnifier_rect(
            pt,
            mon_bounds,
            PhysicalSize::new(box_w, box_h),
            (18.0 * s).round() as i32,
        );

        let bg = ColorRgba::from_rgb_u8(22, 24, 29, 0.96);
        let border = ColorRgba::from_rgb_u8(255, 255, 255, 0.18);
        canvas.fill_rounded_rect(rect, 7.0 * s, bg);
        canvas.stroke_rounded_rect(rect, 7.0 * s, border, 1.0 * s);

        let pad = (6.0 * s).round() as i32;
        let zoom_h = (106.0 * s).round() as i32;
        let zoom_rect = PhysicalRect::new(
            rect.left + pad,
            rect.top + pad,
            rect.right - pad,
            rect.top + pad + zoom_h,
        );
        canvas.draw_magnifier_sample(pt, zoom_rect, 5);
        canvas.stroke_rect(zoom_rect, ColorRgba::from_rgb_u8(255, 255, 255, 0.25), 1.0 * s);

        // 中心像素十字准星框
        let cell_w = zoom_rect.width() as f32 / 11.0;
        let cell_h = zoom_rect.height() as f32 / 11.0;
        let cx0 = (zoom_rect.left as f32 + cell_w * 5.0).round() as i32;
        let cy0 = (zoom_rect.top as f32 + cell_h * 5.0).round() as i32;
        let center_cell = PhysicalRect::new(
            cx0,
            cy0,
            (cx0 as f32 + cell_w).round() as i32,
            (cy0 as f32 + cell_h).round() as i32,
        );
        canvas.stroke_rect(center_cell, ColorRgba::from_rgb_u8(76, 194, 255, 0.95), 1.5 * s);

        let rgb = self.frozen.pixel_at_virtual(pt).unwrap_or_default();
        let info_top = zoom_rect.bottom + (5.0 * s).round() as i32;

        // 坐标行
        canvas.draw_text(
            &format!("POS ({}, {})", pt.x, pt.y),
            PhysicalRect::new(
                rect.left + pad,
                info_top,
                rect.right - pad,
                info_top + (18.0 * s).round() as i32,
            ),
            TextStyle {
                size_dip: 11.0 * s,
                weight: FontWeight::Regular,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(190, 196, 208, 1.0),
            },
        );

        // 色块 + HEX 行
        let swatch_top = info_top + (20.0 * s).round() as i32;
        let sw_sz = (14.0 * s).round() as i32;
        let sw_rect = PhysicalRect::new(
            rect.left + pad,
            swatch_top + 2,
            rect.left + pad + sw_sz,
            swatch_top + 2 + sw_sz,
        );
        canvas.fill_rounded_rect(sw_rect, 3.0 * s, pixel_to_rgba(rgb, 1.0));
        canvas.stroke_rounded_rect(
            sw_rect,
            3.0 * s,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.6),
            1.0,
        );

        let hex_line = format!("{}  ({})", rgb.to_hex(), rgb.to_rgb_label());
        canvas.draw_text(
            &hex_line,
            PhysicalRect::new(
                sw_rect.right + (6.0 * s).round() as i32,
                swatch_top,
                rect.right - pad,
                swatch_top + (18.0 * s).round() as i32,
            ),
            TextStyle {
                size_dip: 11.0 * s,
                weight: FontWeight::SemiBold,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(245, 247, 250, 1.0),
            },
        );

        let tip_text = self
            .copied_hex_toast
            .as_deref()
            .unwrap_or("按 C 复制色值 · 右键/Esc 退出");
        canvas.draw_text(
            tip_text,
            PhysicalRect::new(
                rect.left + pad,
                swatch_top + (20.0 * s).round() as i32,
                rect.right - pad,
                rect.bottom - 3,
            ),
            TextStyle {
                size_dip: 10.2 * s,
                weight: FontWeight::Regular,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: if self.copied_hex_toast.is_some() {
                    ColorRgba::from_rgb_u8(108, 203, 95, 1.0)
                } else {
                    ColorRgba::from_rgb_u8(148, 154, 168, 1.0)
                },
            },
        );
    }
}

impl OverlayWindowDelegate for ScreenshotOverlayView {
    fn on_attached(&mut self, _hwnd_raw: isize, uia_prober: Option<AsyncUiaProber>) {
        self.uia_prober = uia_prober;
    }

    fn on_paint(&mut self, canvas: &mut OverlayCanvas<'_>) {
        let vbounds = self.frozen.bounds();
        canvas.draw_full_frozen_desktop();
        canvas.fill_rect(vbounds, ColorRgba::from_rgb_u8(0, 0, 0, 0.46));

        let active_rect = self.selection.active_rect();
        if let Some(rect) = active_rect {
            let draft_item = self.current_draft_item();
            if self.selection.phase() == SelectionPhase::Locked {
                self.ensure_mosaic_preview(rect, draft_item.as_ref());
            }

            if let Some((_, _, ref mosaic_img)) = self.cached_mosaic_preview {
                canvas.draw_bgra_patch(mosaic_img, rect);
            } else {
                canvas.draw_bright_frozen_region(rect);
            }

            if self.selection.phase() == SelectionPhase::Locked {
                canvas.draw_clipped_annotations(
                    rect,
                    self.annotations.items(),
                    draft_item.as_ref(),
                );
            }

            let accent = ColorRgba::from_rgb_u8(76, 194, 255, 1.0);
            let s = self.scale_at(PhysicalPoint::new(rect.left, rect.top));
            let border_w = if self.selection.phase() == SelectionPhase::HoveringCandidate {
                2.2 * s
            } else {
                1.6 * s
            };
            canvas.stroke_rect(rect, accent, border_w);

            // 左上角物理像素尺寸胶囊
            let badge_w = (108.0 * s).round() as i32;
            let badge_h = (22.0 * s).round() as i32;
            let by = if rect.top - badge_h - 4 >= vbounds.top {
                rect.top - badge_h - 4
            } else {
                rect.top + 4
            };
            let size_badge = PhysicalRect::new(rect.left, by, rect.left + badge_w, by + badge_h);
            canvas.fill_rounded_rect(
                size_badge,
                4.0 * s,
                ColorRgba::from_rgb_u8(20, 22, 27, 0.90),
            );
            canvas.draw_text(
                &format!("{} × {} px", rect.width(), rect.height()),
                size_badge,
                TextStyle {
                    size_dip: 11.0 * s,
                    weight: FontWeight::SemiBold,
                    align: TextAlign::Center,
                    vcenter: true,
                    wrap: false,
                    color: ColorRgba::from_rgb_u8(245, 247, 250, 1.0),
                },
            );

            // 已锁定选区时绘制 8 控制柄与悬浮标注工具栏
            if self.selection.phase() == SelectionPhase::Locked {
                let hr = (4.2 * s).max(4.0);
                for (_, center) in SelectionModel::handle_centers(rect) {
                    canvas.fill_circle(center, hr + 1.2, accent);
                    canvas.fill_circle(
                        center,
                        hr - 0.5,
                        ColorRgba::from_rgb_u8(255, 255, 255, 1.0),
                    );
                }

                self.toolbar.paint(
                    canvas,
                    rect,
                    &self.monitors,
                    self.active_tool,
                    self.color_index,
                    self.thickness,
                    self.annotations.can_undo(),
                    self.annotations.can_redo(),
                );
            } else {
                self.toolbar.clear_layout();
            }
        } else {
            self.toolbar.clear_layout();
        }

        // 未锁定选区或正在拉框时展示 11x11 像素放大镜与坐标/HEX 拾色面板
        if self.selection.phase() != SelectionPhase::Locked {
            self.paint_magnifier(canvas);
        }
    }

    fn on_mouse_move(&mut self, virtual_pt: PhysicalPoint) -> (OverlayResponse, OverlayCursor) {
        self.cursor_virtual = virtual_pt;
        self.copied_hex_toast = None;

        if let Some(ref mut draft) = self.draft {
            match draft {
                DrawingDraft::Shape { current, .. } => {
                    *current = virtual_pt;
                    return (OverlayResponse::Repaint, OverlayCursor::Cross);
                }
                DrawingDraft::Stroke { points, .. } => {
                    let should_push = points.last().is_none_or(|last| {
                        (last.x - virtual_pt.x).abs() + (last.y - virtual_pt.y).abs() >= 2
                    });
                    if should_push {
                        points.push(virtual_pt);
                    }
                    return (OverlayResponse::Repaint, OverlayCursor::Cross);
                }
                DrawingDraft::TextInput { .. } => {}
            }
        }

        if self.adjusting_selection || matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. }) {
            let changed = self.selection.update_pointer_drag(virtual_pt);
            if changed {
                self.cached_mosaic_preview = None;
            }
            let cur = self.resolve_cursor(virtual_pt);
            return (
                if changed {
                    OverlayResponse::Repaint
                } else {
                    OverlayResponse::None
                },
                cur,
            );
        }

        if self.selection.phase() == SelectionPhase::HoveringCandidate {
            if let Some(prober) = self.uia_prober.as_ref() {
                prober.request_probe(virtual_pt);
            }
            self.refresh_hover_candidates();
            return (OverlayResponse::Repaint, OverlayCursor::Cross);
        }

        let tb_changed = self.toolbar.update_hover(virtual_pt);
        let cur = self.resolve_cursor(virtual_pt);
        (
            if tb_changed {
                OverlayResponse::Repaint
            } else {
                OverlayResponse::None
            },
            cur,
        )
    }

    fn on_left_down(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse {
        self.cursor_virtual = virtual_pt;

        // 1. 优先响应悬浮工具栏点击（在 on_left_up 触发动作，按下时阻断底层框选穿透）
        if self.toolbar.contains_point(virtual_pt) {
            return OverlayResponse::None;
        }

        if self.selection.phase() != SelectionPhase::Locked {
            let hr = self.handle_radius_at(virtual_pt);
            self.selection.begin_pointer_down(virtual_pt, hr);
            return OverlayResponse::Repaint;
        }

        // 2. 已锁定选区：8 控制柄永远优先可拖拽调整选区边框
        let hr = self.handle_radius_at(virtual_pt);
        let hit = self.selection.hit_test(virtual_pt, hr);
        if matches!(hit, SelectionHit::Handle(_)) {
            self.commit_text_draft_if_any();
            self.adjusting_selection = self.selection.begin_pointer_down(virtual_pt, hr);
            return OverlayResponse::Repaint;
        }

        // 3. 选区内部：若激活了标注工具则绘制图元，否则整体拖动平移选区
        if hit == SelectionHit::InsideBody {
            if let Some(tool) = self.active_tool {
                self.commit_text_draft_if_any();
                match tool {
                    AnnotationTool::Rect | AnnotationTool::Ellipse | AnnotationTool::Arrow => {
                        self.draft = Some(DrawingDraft::Shape {
                            tool,
                            start: virtual_pt,
                            current: virtual_pt,
                        });
                    }
                    AnnotationTool::Freehand | AnnotationTool::Mosaic => {
                        self.draft = Some(DrawingDraft::Stroke {
                            tool,
                            points: vec![virtual_pt],
                        });
                    }
                    AnnotationTool::StepBadge => {
                        let s = self.scale_at(virtual_pt);
                        let num = self.annotations.next_step_number();
                        self.annotations.push(AnnotationItem::StepBadge {
                            center: virtual_pt,
                            number: num,
                            color: self.current_color(),
                            radius_px: 13.0 * s,
                        });
                    }
                    AnnotationTool::Text => {
                        self.draft = Some(DrawingDraft::TextInput {
                            anchor: virtual_pt,
                            buffer: String::new(),
                        });
                    }
                }
                return OverlayResponse::Repaint;
            } else {
                self.adjusting_selection = self.selection.begin_pointer_down(virtual_pt, hr);
                return OverlayResponse::Repaint;
            }
        }

        self.commit_text_draft_if_any();
        OverlayResponse::Repaint
    }

    fn on_left_up(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse {
        self.cursor_virtual = virtual_pt;

        if self.toolbar.contains_point(virtual_pt) {
            if let Some(act) = self.toolbar.hit_test(virtual_pt) {
                return self.execute_toolbar_action(act);
            }
            return OverlayResponse::None;
        }

        // 提交形状或自由轨迹草稿至 UndoRedoStack
        if matches!(
            self.draft,
            Some(DrawingDraft::Shape { .. } | DrawingDraft::Stroke { .. })
        ) {
            let item_opt = self.current_draft_item();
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
                    self.annotations.push(item);
                    self.cached_mosaic_preview = None;
                }
            }
            return OverlayResponse::Repaint;
        }

        if self.adjusting_selection || matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. }) {
            self.selection.end_pointer_up(virtual_pt);
            self.adjusting_selection = false;
            self.cached_mosaic_preview = None;
            return OverlayResponse::Repaint;
        }

        OverlayResponse::None
    }

    fn on_left_double_click(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse {
        if self.toolbar.contains_point(virtual_pt) {
            return OverlayResponse::None;
        }
        // 已确认产品决策：双击选区内部固定执行「复制到剪贴板并退出」（文字编辑输入态下除外）
        if !matches!(self.draft, Some(DrawingDraft::TextInput { .. }))
            && self
                .selection
                .locked_selection()
                .is_some_and(|r| r.contains(virtual_pt))
        {
            return self.finish_and_copy_clipboard();
        }
        OverlayResponse::None
    }

    fn on_right_up(&mut self, _virtual_pt: PhysicalPoint) -> OverlayResponse {
        if matches!(self.draft, Some(DrawingDraft::TextInput { .. })) {
            self.commit_text_draft_if_any();
            return OverlayResponse::Repaint;
        }
        if self.active_tool.is_some() {
            self.active_tool = None;
            return OverlayResponse::Repaint;
        }
        if self.selection.phase() == SelectionPhase::Locked {
            self.annotations.clear();
            self.cached_mosaic_preview = None;
            self.selection.reset_to_hover();
            self.refresh_hover_candidates();
            return OverlayResponse::Repaint;
        }
        OverlayResponse::CloseSession
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> OverlayResponse {
        // 文字输入激活期间：Enter 提交当前文本，Esc 放弃当前文本，Backspace 删字
        if let Some(DrawingDraft::TextInput { ref mut buffer, .. }) = self.draft {
            match vk {
                VK_ESCAPE => {
                    self.draft = None;
                    return OverlayResponse::Repaint;
                }
                VK_RETURN => {
                    self.commit_text_draft_if_any();
                    return OverlayResponse::Repaint;
                }
                VK_BACK => {
                    buffer.pop();
                    return OverlayResponse::Repaint;
                }
                _ => return OverlayResponse::None,
            }
        }

        match vk {
            VK_ESCAPE => OverlayResponse::CloseSession,
            VK_RETURN if self.selection.phase() == SelectionPhase::Locked => {
                self.finish_and_copy_clipboard()
            }
            VK_F3 if self.selection.phase() == SelectionPhase::Locked => {
                self.finish_and_pin_selection()
            }
            VK_Z if mods.ctrl => {
                if self.annotations.undo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            VK_Y if mods.ctrl => {
                if self.annotations.redo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            VK_S if mods.ctrl && self.selection.phase() == SelectionPhase::Locked => {
                self.finish_and_save_png()
            }
            VK_C if !mods.ctrl && self.selection.phase() != SelectionPhase::Locked => {
                if let Some(rgb) = self.frozen.pixel_at_virtual(self.cursor_virtual) {
                    let hex = rgb.to_hex();
                    if write_text_to_clipboard(None, &hex).is_ok() {
                        self.copied_hex_toast = Some(format!("已复制 {hex} 到剪贴板"));
                    }
                }
                OverlayResponse::Repaint
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN
                if self.selection.phase() == SelectionPhase::Locked =>
            {
                let (dx, dy) = match vk {
                    VK_LEFT => (-1, 0),
                    VK_RIGHT => (1, 0),
                    VK_UP => (0, -1),
                    _ => (0, 1),
                };
                let changed = if mods.shift {
                    self.selection.nudge_size(dx, dy)
                } else {
                    self.selection.nudge_position(dx, dy)
                };
                if changed {
                    self.cached_mosaic_preview = None;
                    OverlayResponse::Repaint
                } else {
                    OverlayResponse::None
                }
            }
            _ => OverlayResponse::None,
        }
    }

    fn on_char(&mut self, ch: char) -> OverlayResponse {
        if let Some(DrawingDraft::TextInput { ref mut buffer, .. }) = self.draft {
            if !ch.is_control() {
                buffer.push(ch);
                return OverlayResponse::Repaint;
            }
        }
        OverlayResponse::None
    }

    fn on_uia_updated(&mut self) -> OverlayResponse {
        if self.selection.phase() != SelectionPhase::HoveringCandidate {
            return OverlayResponse::None;
        }
        if let Some(prober) = self.uia_prober.as_ref() {
            let next = prober.latest_rect();
            if next != self.latest_uia_rect {
                self.latest_uia_rect = next;
                self.refresh_hover_candidates();
                return OverlayResponse::Repaint;
            }
        }
        OverlayResponse::None
    }

    fn on_closed(&mut self) {
        self.uia_prober = None;
        self.cached_mosaic_preview = None;
        self.frozen.pixels.clear();
        self.frozen.pixels.shrink_to_fit();
        *self.active_slot.borrow_mut() = None;

        let health = sample_resource_health();
        self.logger.log(
            LogLevel::Info,
            LogDomain::Ui,
            &format!(
                "screenshot_overlay_closed private_ws_kb={} total_ws_kb={} gdi={} user={}",
                health.private_working_set_kb,
                health.working_set_kb,
                health.gdi_objects,
                health.user_objects
            ),
        );
    }
}
