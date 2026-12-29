//! 极速截图会话控制器与全虚拟桌面交互视图（支持普通截图与快速截图双模式）
//!
//! @description 串联 DXGI/GDI 极速抓屏（零全屏位图冗余拷贝）、窗口快扫与异步 UIA 子控件吸附、11x11 像素放大镜取色、
//!              普通模式（8 控制柄选区 + 共享 AnnotationEditor + 共享工具栏 + 贴图/存盘/复制）与
//!              快速模式（选定区域松手即复制退出，并记录剪贴板序列号供后续原位快速贴图）
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::rc::Rc;

use ergonkit_core::common::{
    dpi_scale, Clock, HotkeySpec, LogDomain, LogLevel, MonitorInfo, PhysicalPoint, PhysicalRect,
    PhysicalSize, TextKey, STANDARD_DPI,
};
use ergonkit_core::screenshot::{
    compute_magnifier_rect, AnnotationEditor, AnnotationTool, BgraImage, CaptureMode, ResizeHandle,
    SelectionHit, SelectionModel, SelectionPhase, ToolbarAction,
};
use ergonkit_platform::diagnostics::{sample_resource_health, AsyncLogger};
use ergonkit_platform::graphics::{
    capture_virtual_desktop, clipboard_sequence_number, compose_selection_image,
    prompt_and_save_png, snapshot_visible_window_bounds, write_image_to_clipboard,
    write_text_to_clipboard, ColorRgba, FontWeight, TextAlign, TextStyle,
};
use ergonkit_platform::win32::{
    create_screenshot_overlay_window, enumerate_monitors, AsyncUiaProber, KeyModifiers,
    OverlayCanvas, OverlayCursor, OverlayResponse, OverlayWindowDelegate, OverlayWindowHandle,
    SystemClock,
};
use ergonkit_ui::widgets::pixel_to_rgba;

use super::pin_manager::PinWindowManager;
use super::toolbar::AnnotationToolbar;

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

/// 极速截图会话总协调器（单例防重入）
///
/// @description 统一调度普通截图（Normal）与快速截图（Quick），确保同一时刻至多存在一个冻结遮罩并零冗余拷贝上传位图
/// @author Ahxin
/// @date 2026-12-29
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

    /// 发起一次全虚拟桌面极速抓屏并拉起指定模式的冻结选区遮罩（已有活跃会话时自动忽略重入）
    pub fn start_capture(
        &self,
        mode: CaptureMode,
        smart_window_snap: bool,
        pin_hotkey: HotkeySpec,
    ) {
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
        // 所有权直接移交至视图，宿主通过 frozen_image() 借用上传位图，消除整屏 ~20-30MB 冗余克隆
        let view = Box::new(ScreenshotOverlayView::new(
            mode,
            pin_hotkey,
            outcome.image,
            monitors,
            window_candidates,
            smart_window_snap,
            Rc::clone(&self.pin_manager),
            Rc::clone(&active_slot),
            self.logger.clone(),
        ));

        match create_screenshot_overlay_window(smart_window_snap, view) {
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

    /// 响应贴图热键：若当前没有处于截图遮罩态，则从剪贴板创建桌面贴图（刚截完图自动原位贴图）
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
        self.pin_manager.borrow_mut().destroy_all();
    }
}

struct ScreenshotOverlayView {
    mode: CaptureMode,
    pin_hotkey: HotkeySpec,
    frozen: BgraImage,
    monitors: Vec<MonitorInfo>,
    base_window_candidates: Vec<PhysicalRect>,
    uia_prober: Option<AsyncUiaProber>,
    latest_uia_rect: Option<PhysicalRect>,
    selection: SelectionModel,
    toolbar: AnnotationToolbar,
    editor: AnnotationEditor,
    adjusting_selection: bool,
    cached_mosaic_preview: Option<(PhysicalRect, u64, BgraImage)>,
    cursor_virtual: PhysicalPoint,
    copied_hex_toast: Option<String>,
    smart_snap: bool,
    pin_manager: Rc<RefCell<PinWindowManager>>,
    active_slot: Rc<RefCell<Option<OverlayWindowHandle>>>,
    logger: AsyncLogger,
}

impl ScreenshotOverlayView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        mode: CaptureMode,
        pin_hotkey: HotkeySpec,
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
            mode,
            pin_hotkey,
            frozen,
            monitors,
            base_window_candidates,
            uia_prober: None,
            latest_uia_rect: None,
            selection: SelectionModel::new(vbounds),
            toolbar: AnnotationToolbar::new(),
            editor: AnnotationEditor::new(),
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

    fn finish_and_copy_clipboard(&mut self) -> OverlayResponse {
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        match compose_selection_image(&self.frozen, sel, self.editor.items()) {
            Ok(img) => {
                if let Err(e) = write_image_to_clipboard(None, &img) {
                    self.logger.log(
                        LogLevel::Error,
                        LogDomain::Capture,
                        &format!("clipboard_write_failed err={e}"),
                    );
                    return OverlayResponse::Repaint;
                }
                let seq = clipboard_sequence_number();
                self.pin_manager
                    .borrow_mut()
                    .record_copied_capture(seq, PhysicalPoint::new(sel.left, sel.top));
                let mode_tag = match self.mode {
                    CaptureMode::Normal => "normal",
                    CaptureMode::Quick => "quick",
                };
                self.logger.log(
                    LogLevel::Info,
                    LogDomain::Capture,
                    &format!(
                        "copied_to_clipboard mode={mode_tag} size={}x{} annotations={}",
                        img.width,
                        img.height,
                        self.editor.items().len()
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
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        match compose_selection_image(&self.frozen, sel, self.editor.items()) {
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
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        let Ok(img) = compose_selection_image(&self.frozen, sel, self.editor.items()) else {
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
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        match action {
            ToolbarAction::SelectTool(tool) => {
                self.editor.toggle_tool(tool);
                OverlayResponse::Repaint
            }
            ToolbarAction::SelectColor(idx) => {
                self.editor.set_color_index(idx);
                OverlayResponse::Repaint
            }
            ToolbarAction::SelectThickness(th) => {
                self.editor.set_thickness(th);
                OverlayResponse::Repaint
            }
            ToolbarAction::Undo => {
                if self.editor.undo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            ToolbarAction::Redo => {
                if self.editor.redo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            ToolbarAction::PinSelection => self.finish_and_pin_selection(),
            ToolbarAction::SavePng => self.finish_and_save_png(),
            ToolbarAction::Cancel => OverlayResponse::CloseSession,
            ToolbarAction::Finish | ToolbarAction::CopyImage => self.finish_and_copy_clipboard(),
        }
    }

    fn resolve_cursor(&self, pt: PhysicalPoint) -> OverlayCursor {
        if self.toolbar.contains_point(pt) {
            return if self.toolbar.hit_test(pt).is_some() {
                OverlayCursor::Hand
            } else {
                OverlayCursor::Arrow
            };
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
            SelectionHit::InsideBody => match self.editor.active_tool() {
                None => OverlayCursor::SizeAll,
                Some(AnnotationTool::Text) => OverlayCursor::IBeam,
                Some(_) => OverlayCursor::Cross,
            },
            SelectionHit::Outside => OverlayCursor::Arrow,
        }
    }

    fn ensure_mosaic_preview(&mut self, sel: PhysicalRect, scale: f32) {
        if !self.editor.has_committed_mosaic() && !self.editor.has_draft_mosaic() {
            self.cached_mosaic_preview = None;
            return;
        }

        let rev = if self.editor.has_draft_mosaic() {
            u64::MAX
        } else {
            self.editor.mosaic_revision()
        };
        if rev != u64::MAX {
            if let Some((cached_rect, cached_rev, _)) = self.cached_mosaic_preview.as_ref() {
                if *cached_rect == sel && *cached_rev == rev {
                    return;
                }
            }
        }

        self.cached_mosaic_preview = self
            .editor
            .build_mosaic_image(&self.frozen, sel, scale)
            .map(|sub| (sel, rev, sub));
    }

    fn matches_pin_hotkey(&self, vk: u32, mods: KeyModifiers) -> bool {
        vk == self.pin_hotkey.vk
            && mods.ctrl == self.pin_hotkey.ctrl
            && mods.alt == self.pin_hotkey.alt
            && mods.shift == self.pin_hotkey.shift
            && mods.win == self.pin_hotkey.win
    }

    fn paint_magnifier(&self, canvas: &mut OverlayCanvas<'_>) {
        let pt = self.cursor_virtual;
        let s = self.scale_at(pt);
        let mon_bounds = self.monitor_at(pt).map_or(self.frozen.bounds(), |m| m.bounds);
        let box_w = (156.0 * s).round() as u32;
        let box_h = (178.0 * s).round() as u32;
        let rect = compute_magnifier_rect(
            pt,
            mon_bounds,
            PhysicalSize::new(box_w, box_h),
            (18.0 * s).round() as i32,
        );

        let bg = ColorRgba::from_rgb_u8(22, 24, 29, 0.96);
        let border = if self.mode == CaptureMode::Quick {
            ColorRgba::from_rgb_u8(52, 199, 89, 0.55)
        } else {
            ColorRgba::from_rgb_u8(255, 255, 255, 0.18)
        };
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
        canvas.stroke_rect(
            zoom_rect,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.25),
            1.0 * s,
        );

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
        let crosshair_col = if self.mode == CaptureMode::Quick {
            ColorRgba::from_rgb_u8(52, 199, 89, 0.95)
        } else {
            ColorRgba::from_rgb_u8(76, 194, 255, 0.95)
        };
        canvas.stroke_rect(center_cell, crosshair_col, 1.5 * s);

        let rgb = self.frozen.pixel_at_virtual(pt).unwrap_or_default();
        let info_top = zoom_rect.bottom + (5.0 * s).round() as i32;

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

        let locale_rc = self.pin_manager.borrow().locale();
        let loc = locale_rc.borrow();
        let default_tip = match self.mode {
            CaptureMode::Quick => loc.get(TextKey::OverlayTipQuick),
            CaptureMode::Normal => loc.get(TextKey::OverlayTipNormal),
        };
        let tip_text = self.copied_hex_toast.as_deref().unwrap_or(default_tip);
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
                color: if self.copied_hex_toast.is_some() || self.mode == CaptureMode::Quick {
                    ColorRgba::from_rgb_u8(108, 203, 95, 1.0)
                } else {
                    ColorRgba::from_rgb_u8(148, 154, 168, 1.0)
                },
            },
        );
    }
}

impl OverlayWindowDelegate for ScreenshotOverlayView {
    fn frozen_image(&self) -> &BgraImage {
        &self.frozen
    }

    fn on_attached(&mut self, _hwnd_raw: isize, uia_prober: Option<AsyncUiaProber>) {
        self.uia_prober = uia_prober;
    }

    fn on_paint(&mut self, canvas: &mut OverlayCanvas<'_>) {
        let vbounds = self.frozen.bounds();
        canvas.draw_full_frozen_desktop();
        canvas.fill_rect(vbounds, ColorRgba::from_rgb_u8(0, 0, 0, 0.46));

        let active_rect = self.selection.active_rect();
        if let Some(rect) = active_rect {
            let s_cur = self.scale_at(self.cursor_virtual);
            let draft_item = self.editor.current_draft_item(s_cur);
            if self.selection.phase() == SelectionPhase::Locked {
                self.ensure_mosaic_preview(rect, s_cur);
            }

            if let Some((_, _, ref mosaic_img)) = self.cached_mosaic_preview {
                canvas.draw_bgra_patch(mosaic_img, rect);
            } else {
                canvas.draw_bright_frozen_region(rect);
            }

            if self.selection.phase() == SelectionPhase::Locked {
                canvas.draw_clipped_annotations(rect, self.editor.items(), draft_item.as_ref());
            }

            let accent = if self.mode == CaptureMode::Quick {
                ColorRgba::from_rgb_u8(52, 199, 89, 1.0)
            } else {
                ColorRgba::from_rgb_u8(76, 194, 255, 1.0)
            };
            let s = self.scale_at(PhysicalPoint::new(rect.left, rect.top));
            let border_w = if self.selection.phase() == SelectionPhase::HoveringCandidate {
                2.2 * s
            } else {
                1.6 * s
            };
            canvas.stroke_rect(rect, accent, border_w);

            // 左上角物理像素尺寸胶囊（快速截图带绿色高对比标识）
            let badge_label = if self.mode == CaptureMode::Quick {
                format!("⚡ {} × {} px", rect.width(), rect.height())
            } else {
                format!("{} × {} px", rect.width(), rect.height())
            };
            let badge_w = ((if self.mode == CaptureMode::Quick {
                122.0
            } else {
                108.0
            }) * s)
                .round() as i32;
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
                &badge_label,
                size_badge,
                TextStyle {
                    size_dip: 11.0 * s,
                    weight: FontWeight::SemiBold,
                    align: TextAlign::Center,
                    vcenter: true,
                    wrap: false,
                    color: if self.mode == CaptureMode::Quick {
                        ColorRgba::from_rgb_u8(108, 220, 128, 1.0)
                    } else {
                        ColorRgba::from_rgb_u8(245, 247, 250, 1.0)
                    },
                },
            );

            // 普通模式锁定选区后绘制 8 控制柄与共享悬浮标注工具栏
            if self.mode == CaptureMode::Normal && self.selection.phase() == SelectionPhase::Locked {
                let hr = (4.2 * s).max(4.0);
                for (_, center) in SelectionModel::handle_centers(rect) {
                    canvas.fill_circle(center, hr + 1.2, accent);
                    canvas.fill_circle(
                        center,
                        hr - 0.5,
                        ColorRgba::from_rgb_u8(255, 255, 255, 1.0),
                    );
                }

                let loc_rc = self.pin_manager.borrow().locale();
                let loc = loc_rc.borrow();
                self.toolbar
                    .paint(canvas, rect, &self.monitors, &self.editor, &loc);
            } else {
                self.toolbar.clear_layout();
            }
        } else {
            self.toolbar.clear_layout();
        }

        if self.selection.phase() != SelectionPhase::Locked {
            self.paint_magnifier(canvas);
        }
    }

    fn on_mouse_move(&mut self, virtual_pt: PhysicalPoint) -> (OverlayResponse, OverlayCursor) {
        self.cursor_virtual = virtual_pt;
        self.copied_hex_toast = None;

        if self.editor.is_drawing_pointer() {
            let changed = self.editor.update_pointer(virtual_pt);
            return (
                if changed {
                    OverlayResponse::Repaint
                } else {
                    OverlayResponse::None
                },
                OverlayCursor::Cross,
            );
        }

        if self.adjusting_selection
            || matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. })
        {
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

        if self.toolbar.contains_point(virtual_pt) {
            return OverlayResponse::None;
        }

        if self.selection.phase() != SelectionPhase::Locked {
            let hr = self.handle_radius_at(virtual_pt);
            self.selection.begin_pointer_down(virtual_pt, hr);
            return OverlayResponse::Repaint;
        }

        let hr = self.handle_radius_at(virtual_pt);
        let hit = self.selection.hit_test(virtual_pt, hr);
        let scale = self.scale_at(virtual_pt);
        if matches!(hit, SelectionHit::Handle(_)) {
            self.editor.commit_text_draft(scale);
            self.adjusting_selection = self.selection.begin_pointer_down(virtual_pt, hr);
            return OverlayResponse::Repaint;
        }

        if hit == SelectionHit::InsideBody {
            if self.editor.active_tool().is_some() {
                self.editor.begin_pointer(virtual_pt, scale);
                return OverlayResponse::Repaint;
            } else {
                self.adjusting_selection = self.selection.begin_pointer_down(virtual_pt, hr);
                return OverlayResponse::Repaint;
            }
        }

        self.editor.commit_text_draft(scale);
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

        let scale = self.scale_at(virtual_pt);
        if self.editor.end_pointer(scale) {
            self.cached_mosaic_preview = None;
            return OverlayResponse::Repaint;
        }

        if self.adjusting_selection
            || matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. })
        {
            self.selection.end_pointer_up(virtual_pt);
            self.adjusting_selection = false;
            self.cached_mosaic_preview = None;

            // 快速截图模式：选定区域锁定瞬间直接复制并退出，便于立即按贴图热键原位贴图
            if self.mode == CaptureMode::Quick
                && self.selection.phase() == SelectionPhase::Locked
                && self.selection.locked_selection().is_some()
            {
                return self.finish_and_copy_clipboard();
            }

            return OverlayResponse::Repaint;
        }

        OverlayResponse::None
    }

    fn on_left_double_click(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse {
        if self.toolbar.contains_point(virtual_pt) {
            return OverlayResponse::None;
        }
        if !self.editor.is_text_editing()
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
        let scale = self.scale_at(self.cursor_virtual);
        if self.editor.is_text_editing() {
            self.editor.commit_text_draft(scale);
            return OverlayResponse::Repaint;
        }
        if self.editor.active_tool().is_some() {
            self.editor.set_active_tool(None);
            return OverlayResponse::Repaint;
        }
        if self.selection.phase() == SelectionPhase::Locked {
            self.editor.clear();
            self.cached_mosaic_preview = None;
            self.selection.reset_to_hover();
            self.refresh_hover_candidates();
            return OverlayResponse::Repaint;
        }
        OverlayResponse::CloseSession
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> OverlayResponse {
        let scale = self.scale_at(self.cursor_virtual);
        if self.editor.is_text_editing() {
            return match vk {
                VK_ESCAPE => {
                    self.editor.cancel_text_draft();
                    OverlayResponse::Repaint
                }
                VK_RETURN => {
                    self.editor.commit_text_draft(scale);
                    OverlayResponse::Repaint
                }
                VK_BACK => {
                    self.editor.backspace_text();
                    OverlayResponse::Repaint
                }
                _ => OverlayResponse::None,
            };
        }

        // 普通截图选区锁定时，按用户配置的自定义贴图热键直接原位贴图
        if self.selection.phase() == SelectionPhase::Locked && self.matches_pin_hotkey(vk, mods) {
            return self.finish_and_pin_selection();
        }

        match vk {
            VK_ESCAPE => OverlayResponse::CloseSession,
            VK_RETURN if self.selection.phase() == SelectionPhase::Locked => {
                self.finish_and_copy_clipboard()
            }
            VK_Z if mods.ctrl => {
                if self.editor.undo() {
                    self.cached_mosaic_preview = None;
                }
                OverlayResponse::Repaint
            }
            VK_Y if mods.ctrl => {
                if self.editor.redo() {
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
                        let loc_rc = self.pin_manager.borrow().locale();
                        let loc = loc_rc.borrow();
                        self.copied_hex_toast = Some(loc.fmt1(TextKey::OverlayCopiedHex, &hex));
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
        if self.editor.push_text_char(ch) {
            OverlayResponse::Repaint
        } else {
            OverlayResponse::None
        }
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
