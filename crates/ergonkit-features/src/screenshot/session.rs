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
    clamp_pin_move_to_monitors, compute_magnifier_rect, refine_window_frame_bounds,
    AnnotationEditor, AnnotationTool, BgraImage, CaptureMode, ResizeHandle, SelectionHit,
    SelectionModel, SelectionPhase, ToolbarAction, WindowSnapNode,
};
use ergonkit_platform::diagnostics::{sample_resource_health, AsyncLogger};
use ergonkit_platform::graphics::{
    capture_virtual_desktop, clipboard_sequence_number, compose_selection_image,
    current_cursor_position, prompt_and_save_png, prompt_and_save_region_png,
    snapshot_visible_window_hierarchy, write_image_to_clipboard,
    write_image_to_clipboard_returning_png, write_region_to_clipboard,
    write_region_to_clipboard_returning_png, write_text_to_clipboard, ColorRgba, FontWeight,
    SharedDCompLease, TextAlign, TextStyle,
};
use ergonkit_platform::win32::{
    create_screenshot_overlay_window, enumerate_monitors, AsyncUiaProber, KeyModifiers,
    OverlayCanvas, OverlayCursor, OverlayResponse, OverlayWindowDelegate, OverlayWindowHandle,
    SystemClock,
};
use ergonkit_ui::widgets::pixel_to_rgba;

use super::pin_manager::PinWindowManager;
use super::toolbar::AnnotationToolbar;
use super::{vk_to_move_direction, KeyMoveDriver, VK_LEFT, VK_RIGHT};

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_SHIFT: u32 = 0x10;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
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
        let mut window_nodes = if smart_window_snap {
            snapshot_visible_window_hierarchy(None)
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

        // 基于已冻结 1:1 物理底图同步收紧顶层窗口外沿（自绘阴影分层窗扫 16px，普通 DWM 窗扫 3px 补平 1px 外沿/DPI 舍入）
        for node in &mut window_nodes {
            let max_trim = if node.is_layered_custom_shadow { 16 } else { 3 };
            let refined = refine_window_frame_bounds(&outcome.image, node.frame_rect, max_trim);
            if refined != node.frame_rect {
                let refined_area = i64::from(refined.width()) * i64::from(refined.height());
                node.frame_rect = refined;
                node.children.retain_mut(|c| {
                    let l = c.left.max(refined.left);
                    let t = c.top.max(refined.top);
                    let r = c.right.min(refined.right);
                    let b = c.bottom.min(refined.bottom);
                    if r - l >= 12 && b - t >= 12 {
                        let clipped = PhysicalRect::new(l, t, r, b);
                        let area = i64::from(clipped.width()) * i64::from(clipped.height());
                        *c = clipped;
                        clipped != refined && area * 100 < refined_area * 94
                    } else {
                        false
                    }
                });
            }
        }

        let active_slot = Rc::clone(&self.active_overlay);
        // 所有权直接移交至视图，宿主通过 frozen_image() 借用上传位图，消除整屏 ~20-30MB 冗余克隆
        let view = Box::new(ScreenshotOverlayView::new(
            mode,
            pin_hotkey,
            outcome.image,
            monitors,
            window_nodes,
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

    /// 响应贴图热键：默认组从剪贴板贴图，非默认组走 Plan B 单窗画册（新图直贴 / 未截图打开 / 再按原地翻页）
    pub fn trigger_pin_from_clipboard(&self) {
        if self.is_session_active() {
            return;
        }
        let monitors = enumerate_monitors();
        if let Err(e) = PinWindowManager::pin_or_step_active_group(&self.pin_manager, &monitors) {
            self.logger.log(
                LogLevel::Warn,
                LogDomain::Pin,
                &format!("pin_from_clipboard_skipped err={e}"),
            );
        }
    }

    /// 优雅退出前关闭所有活跃遮罩与桌面贴图并排空磁盘写盘队列
    pub fn shutdown_all(&self) {
        if let Some(ov) = self.active_overlay.borrow().as_ref() {
            ov.close();
        }
        self.pin_manager.borrow_mut().close_all();
    }
}

/// 延迟至遮罩窗口 GPU 表面销毁后再执行的导出/贴图动作（错峰避开 51 MB 全屏 SwapChain 并发内存峰值）
enum PendingOverlayExport {
    CopyClipboard {
        selection: PhysicalRect,
    },
    PinSelection {
        selection: PhysicalRect,
        /// 仅保持共享 D3D11/D2D/DComp 设备常热，让 51 MB 全屏遮罩表面先彻底销毁再建贴图
        _gpu_handoff: Option<SharedDCompLease>,
    },
}

struct ScreenshotOverlayView {
    mode: CaptureMode,
    pin_hotkey: HotkeySpec,
    frozen: BgraImage,
    monitors: Vec<MonitorInfo>,
    window_nodes: Vec<WindowSnapNode>,
    uia_prober: Option<AsyncUiaProber>,
    latest_uia_chain: Option<(isize, Vec<PhysicalRect>)>,
    last_frontmost_hwnd: Option<isize>,
    selection: SelectionModel,
    toolbar: AnnotationToolbar,
    editor: AnnotationEditor,
    adjusting_selection: bool,
    space_panning: bool,
    shift_held: bool,
    color_format_rgb: bool,
    show_locked_hint: bool,
    clock: SystemClock,
    boot_qpc: i64,
    key_move: KeyMoveDriver,
    key_move_shift_resize: bool,
    cached_mosaic_preview: Option<(PhysicalRect, u64, BgraImage)>,
    pending_export: Option<PendingOverlayExport>,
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
        window_nodes: Vec<WindowSnapNode>,
        smart_snap: bool,
        pin_manager: Rc<RefCell<PinWindowManager>>,
        active_slot: Rc<RefCell<Option<OverlayWindowHandle>>>,
        logger: AsyncLogger,
    ) -> Self {
        let vbounds = frozen.bounds();
        let fallback_pt = PhysicalPoint::new(
            vbounds.left + vbounds.width() / 2,
            vbounds.top + vbounds.height() / 2,
        );
        let init_pt = current_cursor_position()
            .filter(|pt| vbounds.contains(*pt))
            .unwrap_or(fallback_pt);
        let clock = SystemClock::new();
        let boot_qpc = clock.qpc_now();
        let mut view = Self {
            mode,
            pin_hotkey,
            frozen,
            monitors,
            window_nodes,
            uia_prober: None,
            latest_uia_chain: None,
            last_frontmost_hwnd: None,
            selection: SelectionModel::new(vbounds),
            toolbar: AnnotationToolbar::new(),
            editor: AnnotationEditor::new(),
            adjusting_selection: false,
            space_panning: false,
            shift_held: false,
            color_format_rgb: false,
            show_locked_hint: true,
            clock,
            boot_qpc,
            key_move: KeyMoveDriver::new(),
            key_move_shift_resize: false,
            cached_mosaic_preview: None,
            pending_export: None,
            cursor_virtual: init_pt,
            copied_hex_toast: None,
            smart_snap,
            pin_manager,
            active_slot,
            logger,
        };
        view.refresh_hover_candidates();
        view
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

    fn now_us(&self) -> u64 {
        self.clock.elapsed_us(self.boot_qpc, self.clock.qpc_now())
    }

    fn overlay_handle(&self) -> Option<OverlayWindowHandle> {
        *self.active_slot.borrow()
    }

    fn stop_key_move(&mut self) {
        if self.key_move.is_active() {
            self.key_move.reset();
        }
        self.key_move_shift_resize = false;
        if let Some(h) = self.overlay_handle() {
            h.set_key_move_timer(None);
        }
    }

    /// 方向键微调/长按加速推进：
    /// - 悬停态 / 拖拽新选区态 / 拖柄缩放态：精准移动截屏坐标点（多屏 1×1 钳位 + 同步系统光标 + 实时更新放大镜与选区）；
    /// - 锁定选区态（未选标注工具）：整体平移选区（多屏并集面积 0px 贴边钳位）或 `Shift+方向键` 平滑调节宽高
    fn apply_overlay_key_delta(&mut self, dx: i32, dy: i32) -> (bool, bool, bool) {
        if dx == 0 && dy == 0 {
            return (false, false, false);
        }

        let adjust_cursor_point = self.selection.phase() != SelectionPhase::Locked
            || self.selection.is_resizing();

        if adjust_cursor_point {
            let prev = self.cursor_virtual;
            let cursor_rect = PhysicalRect::new(prev.x, prev.y, prev.x + 1, prev.y + 1);
            let (ax, ay) = clamp_pin_move_to_monitors(cursor_rect, dx, dy, &self.monitors);
            let blocked_x = dx != 0 && ax != dx;
            let blocked_y = dy != 0 && ay != dy;
            if ax == 0 && ay == 0 {
                return (false, blocked_x, blocked_y);
            }

            let next_pt = PhysicalPoint::new(prev.x.saturating_add(ax), prev.y.saturating_add(ay));
            self.cursor_virtual = next_pt;
            self.copied_hex_toast = None;

            if let Some(h) = self.overlay_handle() {
                h.sync_cursor_pos(next_pt);
            }

            if self.space_panning
                && matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. })
            {
                let _ = self.selection.pan_dragging_new(ax, ay, prev);
            } else if self.adjusting_selection
                || matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. })
            {
                if self.selection.update_pointer_drag(next_pt) {
                    self.cached_mosaic_preview = None;
                }
            } else if self.selection.phase() == SelectionPhase::HoveringCandidate {
                self.refresh_hover_candidates();
                if let (Some(prober), Some(target_hwnd)) =
                    (self.uia_prober.as_ref(), self.last_frontmost_hwnd)
                {
                    prober.request_probe(target_hwnd, next_pt);
                }
            }
            return (true, blocked_x, blocked_y);
        }

        // 锁定选区微调态（未激活标注工具）
        if self.key_move_shift_resize {
            let changed = self.selection.nudge_size(dx, dy);
            if changed {
                self.cached_mosaic_preview = None;
            }
            return (changed, dx != 0 && !changed, dy != 0 && !changed);
        }

        let Some(sel) = self.selection.locked_selection() else {
            return (false, false, false);
        };
        let (ax, ay) = clamp_pin_move_to_monitors(sel, dx, dy, &self.monitors);
        let blocked_x = dx != 0 && ax != dx;
        let blocked_y = dy != 0 && ay != dy;
        let changed = (ax != 0 || ay != 0) && self.selection.nudge_position(ax, ay);
        if changed {
            self.cached_mosaic_preview = None;
        }
        (changed, blocked_x, blocked_y)
    }

    fn refresh_hover_candidates(&mut self) {
        if !self.smart_snap || self.selection.phase() != SelectionPhase::HoveringCandidate {
            return;
        }
        let uia_ref = self
            .latest_uia_chain
            .as_ref()
            .map(|(hwnd, chain)| (*hwnd, chain.as_slice()));
        let front_hwnd = self.selection.update_hover_hierarchy(
            &self.window_nodes,
            self.cursor_virtual,
            uia_ref,
            Some(&self.frozen),
        );
        if front_hwnd != self.last_frontmost_hwnd {
            if self
                .latest_uia_chain
                .as_ref()
                .is_some_and(|(uia_hwnd, _)| Some(*uia_hwnd) != front_hwnd)
            {
                self.latest_uia_chain = None;
            }
            self.last_frontmost_hwnd = front_hwnd;
        }
    }

    fn finish_and_copy_clipboard(&mut self) -> OverlayResponse {
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        // 错峰导出：先关闭销毁 51 MB 全屏遮罩 GPU SwapChain，再在 on_closed 中零中间拷贝直写剪贴板
        self.pending_export = Some(PendingOverlayExport::CopyClipboard { selection: sel });
        OverlayResponse::CloseSession
    }

    fn finish_and_pin_selection(&mut self) -> OverlayResponse {
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        // 先持有轻量共享设备租约再关闭遮罩：释放 51 MB 全屏 SwapChain 与 17 MB frozen 后再零初始化创建贴图
        self.pending_export = Some(PendingOverlayExport::PinSelection {
            selection: sel,
            _gpu_handoff: SharedDCompLease::acquire().ok(),
        });
        OverlayResponse::CloseSession
    }

    fn finish_and_save_png(&mut self) -> OverlayResponse {
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        let Some(sel) = self.selection.locked_selection() else {
            return OverlayResponse::None;
        };
        let stamp = SystemClock::new().local_datetime().format_file_stamp();
        let default_name = format!("Ergonkit_{stamp}.png");
        // 无标注时直接按选区行切片编码 PNG（零 8 MB crop_virtual 分配）；取消另存为时仍保持遮罩可继续编辑
        let save_res = if self.editor.items().is_empty() {
            prompt_and_save_region_png(None, &default_name, &self.frozen, sel)
        } else {
            let Ok(img) = compose_selection_image(&self.frozen, sel, self.editor.items()) else {
                return OverlayResponse::Repaint;
            };
            prompt_and_save_png(None, &default_name, &img)
        };
        match save_res {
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

    fn release_frozen_pixels(&mut self) {
        self.frozen.pixels.clear();
        self.frozen.pixels.shrink_to_fit();
    }

    fn run_deferred_export(&mut self, pending: PendingOverlayExport) {
        match pending {
            PendingOverlayExport::CopyClipboard { selection: sel } => {
                let ann_count = self.editor.items().len();
                let (store_rc, active_gid, is_default) = {
                    let st_rc = self.pin_manager.borrow().group_store();
                    let (gid, is_def) = {
                        let st = st_rc.borrow();
                        let g = st.active_group();
                        (g.id.clone(), g.is_default)
                    };
                    (st_rc, gid, is_def)
                };

                // 非默认分组直接复用写剪贴板时已编码的 PNG 字节流零拷贝异步落盘（0 ms 额外编码、0 ms 阻塞 UI）
                let write_res: Result<Option<Vec<u8>>, _> = if ann_count == 0 {
                    if is_default {
                        write_region_to_clipboard(None, &self.frozen, sel).map(|()| None)
                    } else {
                        write_region_to_clipboard_returning_png(None, &self.frozen, sel).map(Some)
                    }
                } else {
                    match compose_selection_image(&self.frozen, sel, self.editor.items()) {
                        Ok(img) => {
                            // 标注合成完毕立刻先释放 17 MB 全虚拟桌面 frozen，再执行剪贴板编码写盘
                            self.release_frozen_pixels();
                            if is_default {
                                write_image_to_clipboard(None, &img).map(|()| None)
                            } else {
                                write_image_to_clipboard_returning_png(None, &img).map(Some)
                            }
                        }
                        Err(e) => {
                            self.logger.log(
                                LogLevel::Error,
                                LogDomain::Capture,
                                &format!("compose_failed err={e}"),
                            );
                            return;
                        }
                    }
                };
                match write_res {
                    Ok(png_opt) => {
                        let seq = clipboard_sequence_number();
                        let origin = PhysicalPoint::new(sel.left, sel.top);
                        let persisted_id = if let Some(png_bytes) = png_opt {
                            let dt = self.clock.local_datetime();
                            let stamp = dt.format_file_stamp();
                            let created_ms = dt.to_sortable_stamp();
                            store_rc
                                .borrow_mut()
                                .append_png_bytes(
                                    &active_gid,
                                    png_bytes,
                                    sel.width() as u32,
                                    sel.height() as u32,
                                    origin,
                                    &stamp,
                                    created_ms,
                                )
                                .map(|it| it.id)
                        } else {
                            None
                        };
                        self.pin_manager.borrow_mut().record_copied_capture(
                            seq,
                            origin,
                            active_gid.clone(),
                            persisted_id,
                        );
                        let mode_tag = match self.mode {
                            CaptureMode::Normal => "normal",
                            CaptureMode::Quick => "quick",
                        };
                        self.logger.log(
                            LogLevel::Info,
                            LogDomain::Capture,
                            &format!(
                                "copied_to_clipboard mode={mode_tag} size={}x{} annotations={ann_count} group={active_gid} persisted_item={persisted_id:?}",
                                sel.width(),
                                sel.height()
                            ),
                        );
                    }
                    Err(e) => {
                        self.logger.log(
                            LogLevel::Error,
                            LogDomain::Capture,
                            &format!("clipboard_write_failed err={e}"),
                        );
                    }
                }
            }
            PendingOverlayExport::PinSelection {
                selection: sel,
                _gpu_handoff,
            } => match compose_selection_image(&self.frozen, sel, self.editor.items()) {
                Ok(img) => {
                    // 先彻底释放 17 MB 全虚拟桌面 frozen，再创建/复用贴图窗口，杜绝冻结全屏与贴图 GPU 缓冲重叠
                    self.release_frozen_pixels();
                    let origin = PhysicalPoint::new(sel.left, sel.top);
                    if let Err(e) =
                        PinWindowManager::pin_captured_selection(&self.pin_manager, img, origin)
                    {
                        self.logger.log(
                            LogLevel::Error,
                            LogDomain::Pin,
                            &format!("pin_selection_failed err={e}"),
                        );
                    }
                    drop(_gpu_handoff);
                }
                Err(e) => {
                    self.logger.log(
                        LogLevel::Error,
                        LogDomain::Pin,
                        &format!("compose_for_pin_failed err={e}"),
                    );
                }
            },
        }
    }

    fn execute_toolbar_action(&mut self, action: ToolbarAction) -> OverlayResponse {
        let s = self.scale_at(self.cursor_virtual);
        self.editor.commit_text_draft(s);
        self.show_locked_hint = false;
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
        // 严格 1:1 等比正方形像素网格：15×11 奇数采样阵 + 整数 cell_px，彻底消除 2:1 矩形像素拉伸与靠边畸变
        const MAG_HALF_X: i32 = 7;
        const MAG_HALF_Y: i32 = 5;

        let pt = self.cursor_virtual;
        let s = self.scale_at(pt);
        let mon_bounds = self.monitor_at(pt).map_or(self.frozen.bounds(), |m| m.bounds);
        let pad = (6.0 * s).round() as i32;
        let cell_px = (11.0 * s).round().max(8.0) as i32;
        let zoom_w = (MAG_HALF_X * 2 + 1) * cell_px;
        let zoom_h = (MAG_HALF_Y * 2 + 1) * cell_px;
        let info_area_h = (66.0 * s).round() as i32;
        let box_w = (zoom_w + pad * 2) as u32;
        let box_h = (zoom_h + pad + info_area_h) as u32;
        let rect = compute_magnifier_rect(
            pt,
            mon_bounds,
            PhysicalSize::new(box_w, box_h),
            (18.0 * s).round() as i32,
        );

        // 方案 B 双层立体浮层描边（外暗边防白底融边 + 内微亮边 + 顶部高光，普通/快速模式统一克制风格）
        let outer_shadow = PhysicalRect::new(rect.left - 1, rect.top - 1, rect.right + 1, rect.bottom + 1);
        canvas.stroke_rounded_rect(
            outer_shadow,
            7.6 * s,
            ColorRgba::from_rgb_u8(0, 0, 0, 0.52),
            1.0 * s,
        );
        canvas.fill_rounded_rect(rect, 7.0 * s, ColorRgba::from_rgb_u8(20, 22, 28, 0.96));
        canvas.stroke_rounded_rect(
            rect,
            7.0 * s,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.18),
            1.0 * s,
        );
        canvas.draw_line(
            PhysicalPoint::new(rect.left + (7.0 * s).round() as i32, rect.top + 1),
            PhysicalPoint::new(rect.right - (7.0 * s).round() as i32, rect.top + 1),
            ColorRgba::from_rgb_u8(255, 255, 255, 0.24),
            1.0 * s,
        );

        let zoom_rect = PhysicalRect::new(
            rect.left + pad,
            rect.top + pad,
            rect.left + pad + zoom_w,
            rect.top + pad + zoom_h,
        );
        canvas.draw_magnifier_sample(pt, zoom_rect, MAG_HALF_X, MAG_HALF_Y, cell_px);
        canvas.stroke_rect(
            zoom_rect,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.24),
            1.0 * s,
        );

        // 15×11 等比像素区叠加中心十字轴线与严格像素对齐的双层中心正方形框（零亚像素漂移）
        let cx0 = zoom_rect.left + MAG_HALF_X * cell_px;
        let cy0 = zoom_rect.top + MAG_HALF_Y * cell_px;
        let cx1 = cx0 + cell_px;
        let cy1 = cy0 + cell_px;
        let mid_x = (cx0 + cx1) / 2;
        let mid_y = (cy0 + cy1) / 2;
        let axis_col = ColorRgba::from_rgb_u8(76, 194, 255, 0.46);
        canvas.draw_line(
            PhysicalPoint::new(zoom_rect.left + 1, mid_y),
            PhysicalPoint::new(cx0, mid_y),
            axis_col,
            1.0 * s,
        );
        canvas.draw_line(
            PhysicalPoint::new(cx1, mid_y),
            PhysicalPoint::new(zoom_rect.right - 1, mid_y),
            axis_col,
            1.0 * s,
        );
        canvas.draw_line(
            PhysicalPoint::new(mid_x, zoom_rect.top + 1),
            PhysicalPoint::new(mid_x, cy0),
            axis_col,
            1.0 * s,
        );
        canvas.draw_line(
            PhysicalPoint::new(mid_x, cy1),
            PhysicalPoint::new(mid_x, zoom_rect.bottom - 1),
            axis_col,
            1.0 * s,
        );

        let center_cell = PhysicalRect::new(cx0, cy0, cx1, cy1);
        canvas.stroke_rect(
            PhysicalRect::new(cx0 - 1, cy0 - 1, cx1 + 1, cy1 + 1),
            ColorRgba::from_rgb_u8(0, 0, 0, 0.55),
            1.0 * s,
        );
        canvas.stroke_rect(
            center_cell,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.98),
            1.5 * s,
        );

        let rgb = self.frozen.pixel_at_virtual(pt).unwrap_or_default();
        let info_top = zoom_rect.bottom + (5.0 * s).round() as i32;
        let row_h = (18.0 * s).round() as i32;

        // 上行：左坐标 (X, Y)，右实时选区尺寸 (W × H)
        let pos_label = format!("{}, {}", pt.x, pt.y);
        canvas.draw_text(
            &pos_label,
            PhysicalRect::new(rect.left + pad, info_top, rect.right - pad, info_top + row_h),
            TextStyle {
                size_dip: 10.8 * s,
                weight: FontWeight::Regular,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(196, 203, 214, 1.0),
            },
        );
        if let Some(sel) = self.selection.active_rect() {
            let dim_label = format!("{} × {}", sel.width(), sel.height());
            canvas.draw_text(
                &dim_label,
                PhysicalRect::new(rect.left + pad, info_top, rect.right - pad, info_top + row_h),
                TextStyle {
                    size_dip: 10.5 * s,
                    weight: FontWeight::Regular,
                    align: TextAlign::Trailing,
                    vcenter: true,
                    wrap: false,
                    color: ColorRgba::from_rgb_u8(142, 152, 168, 1.0),
                },
            );
        }

        // 中行：取色块 + HEX/RGB 切换值（按 Shift 一键切换，告别拥挤截断）
        let swatch_top = info_top + (20.0 * s).round() as i32;
        let sw_sz = (13.0 * s).round() as i32;
        let sw_rect = PhysicalRect::new(
            rect.left + pad,
            swatch_top + (2.0 * s).round() as i32,
            rect.left + pad + sw_sz,
            swatch_top + (2.0 * s).round() as i32 + sw_sz,
        );
        canvas.fill_rounded_rect(sw_rect, 3.0 * s, pixel_to_rgba(rgb, 1.0));
        canvas.stroke_rounded_rect(
            sw_rect,
            3.0 * s,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.58),
            1.0,
        );

        let color_val = if self.color_format_rgb {
            rgb.to_rgb_label()
        } else {
            rgb.to_hex()
        };
        canvas.draw_text(
            &color_val,
            PhysicalRect::new(
                sw_rect.right + (6.0 * s).round() as i32,
                swatch_top,
                rect.right - pad - (28.0 * s).round() as i32,
                swatch_top + row_h,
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
        canvas.draw_text(
            if self.color_format_rgb { "RGB" } else { "HEX" },
            PhysicalRect::new(
                rect.right - pad - (30.0 * s).round() as i32,
                swatch_top,
                rect.right - pad,
                swatch_top + row_h,
            ),
            TextStyle {
                size_dip: 9.8 * s,
                weight: FontWeight::Regular,
                align: TextAlign::Trailing,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(136, 148, 166, 0.92),
            },
        );

        // 下行：轻量操作提示（仅成功复制色值瞬间使用绿色 Toast 反馈）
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
                color: if self.copied_hex_toast.is_some() {
                    ColorRgba::from_rgb_u8(108, 203, 95, 1.0)
                } else {
                    ColorRgba::from_rgb_u8(148, 154, 168, 1.0)
                },
            },
        );
    }

    /// 方案 B：在锁定选区四角绘制精密 L 型取景器角标，四边中点绘制精致短胶囊
    fn paint_viewfinder_handles(canvas: &mut OverlayCanvas<'_>, rect: PhysicalRect, s: f32) {
        let max_arm = (rect.width().min(rect.height()) / 3).max(4);
        let arm = ((11.0 * s).round() as i32).clamp(4, max_arm);
        let back_col = ColorRgba::from_rgb_u8(26, 118, 218, 0.92);
        let fore_col = ColorRgba::from_rgb_u8(255, 255, 255, 1.0);
        let back_w = (4.0 * s).max(3.5);
        let fore_w = (2.4 * s).max(2.0);

        let corners: [(PhysicalPoint, PhysicalPoint, PhysicalPoint); 4] = [
            // Top-Left
            (
                PhysicalPoint::new(rect.left, rect.top + arm),
                PhysicalPoint::new(rect.left, rect.top),
                PhysicalPoint::new(rect.left + arm, rect.top),
            ),
            // Top-Right
            (
                PhysicalPoint::new(rect.right - arm, rect.top),
                PhysicalPoint::new(rect.right, rect.top),
                PhysicalPoint::new(rect.right, rect.top + arm),
            ),
            // Bottom-Right
            (
                PhysicalPoint::new(rect.right, rect.bottom - arm),
                PhysicalPoint::new(rect.right, rect.bottom),
                PhysicalPoint::new(rect.right - arm, rect.bottom),
            ),
            // Bottom-Left
            (
                PhysicalPoint::new(rect.left + arm, rect.bottom),
                PhysicalPoint::new(rect.left, rect.bottom),
                PhysicalPoint::new(rect.left, rect.bottom - arm),
            ),
        ];

        for (p0, corner, p1) in corners {
            canvas.draw_line(p0, corner, back_col, back_w);
            canvas.draw_line(corner, p1, back_col, back_w);
            canvas.draw_line(p0, corner, fore_col, fore_w);
            canvas.draw_line(corner, p1, fore_col, fore_w);
        }

        // 四边中点精致短胶囊（选区够宽/高时显示，避免与四角角标挤压）
        let min_span = (40.0 * s).round() as i32;
        let half_len = (7.0 * s).round().max(5.0) as i32;
        let half_th = (2.0 * s).round().max(2.0) as i32;
        let capsule_rim = ColorRgba::from_rgb_u8(76, 194, 255, 0.96);

        if rect.width() >= min_span {
            let mx = rect.left + rect.width() / 2;
            for y in [rect.top, rect.bottom] {
                let pill = PhysicalRect::new(mx - half_len, y - half_th, mx + half_len, y + half_th);
                canvas.fill_rounded_rect(pill, half_th as f32, fore_col);
                canvas.stroke_rounded_rect(pill, half_th as f32, capsule_rim, 1.0 * s);
            }
        }
        if rect.height() >= min_span {
            let my = rect.top + rect.height() / 2;
            for x in [rect.left, rect.right] {
                let pill = PhysicalRect::new(x - half_th, my - half_len, x + half_th, my + half_len);
                canvas.fill_rounded_rect(pill, half_th as f32, fore_col);
                canvas.stroke_rounded_rect(pill, half_th as f32, capsule_rim, 1.0 * s);
            }
        }
    }

    /// 方案 B：选区锁定初态在屏幕底缘居中呈现极轻操作微提示条（动笔或微调后自动消失，自动避让工具栏）
    fn paint_locked_bottom_hint(&self, canvas: &mut OverlayCanvas<'_>, sel: PhysicalRect) {
        let sel_center = PhysicalPoint::new(sel.left + sel.width() / 2, sel.top + sel.height() / 2);
        let mon_bounds = self
            .monitor_at(sel_center)
            .map_or(self.frozen.bounds(), |m| m.bounds);
        let s = self.scale_at(sel_center);

        let locale_rc = self.pin_manager.borrow().locale();
        let loc = locale_rc.borrow();
        let text = loc.fmt1(TextKey::OverlayHintLocked, &self.pin_hotkey.display_label());
        let text_w = estimate_overlay_text_width(&text, s);
        let pill_w = ((text_w + 26.0 * s).round() as i32).min(mon_bounds.width() - 24);
        let pill_h = (26.0 * s).round() as i32;
        let left = mon_bounds.left + (mon_bounds.width() - pill_w) / 2;
        let bottom = mon_bounds.bottom - (18.0 * s).round() as i32;
        let pill_rect = PhysicalRect::new(left, bottom - pill_h, left + pill_w, bottom);

        // 若与悬浮工具栏或选区底部发生重叠则自动隐藏，绝不抢占交互空间
        if let Some(tb) = self.toolbar.bounds_virtual() {
            let overlaps_tb = pill_rect.left < tb.right + 8
                && pill_rect.right > tb.left - 8
                && pill_rect.top < tb.bottom + 8
                && pill_rect.bottom > tb.top - 8;
            if overlaps_tb {
                return;
            }
        }

        let radius = (pill_h as f32) * 0.5;
        canvas.fill_rounded_rect(pill_rect, radius, ColorRgba::from_rgb_u8(16, 18, 24, 0.76));
        canvas.stroke_rounded_rect(
            pill_rect,
            radius,
            ColorRgba::from_rgb_u8(255, 255, 255, 0.16),
            1.0 * s,
        );
        canvas.draw_text(
            &text,
            pill_rect,
            TextStyle {
                size_dip: 11.0 * s,
                weight: FontWeight::Regular,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(230, 236, 245, 0.92),
            },
        );
    }

    /// 处于非默认持久化分组时，在当前屏幕顶部居中呈现极轻防呆胶囊（严格宽度钳位 + 省略号裁剪，按 Tab 临场切组）
    fn paint_active_group_pill(&self, canvas: &mut OverlayCanvas<'_>) {
        let store_rc = self.pin_manager.borrow().group_store();
        let (group_name, item_count, is_default) = {
            let st = store_rc.borrow();
            let g = st.active_group();
            (
                g.name.clone(),
                st.registry().group_item_count(&g.id),
                g.is_default,
            )
        };
        if is_default {
            return;
        }
        let mon_bounds = self
            .monitor_at(self.cursor_virtual)
            .map_or(self.frozen.bounds(), |m| m.bounds);
        let s = self.scale_at(self.cursor_virtual);
        let loc_rc = self.pin_manager.borrow().locale();
        let loc = loc_rc.borrow();
        let text = loc.fmt2(
            TextKey::OverlayGroupSaving,
            &group_name,
            &item_count.to_string(),
        );
        drop(loc);

        let max_pill_w = ((260.0 * s).round() as i32).min(mon_bounds.width() - 32);
        let est_w = (estimate_overlay_text_width(&text, s) + 28.0 * s).round() as i32;
        let pill_w = est_w.clamp((96.0 * s).round() as i32, max_pill_w.max(96));
        let pill_h = (25.0 * s).round() as i32;
        let left = mon_bounds.left + (mon_bounds.width() - pill_w) / 2;
        let top = mon_bounds.top + (14.0 * s).round() as i32;
        let pill_rect = PhysicalRect::new(left, top, left + pill_w, top + pill_h);
        let radius = (pill_h as f32) * 0.5;

        canvas.fill_rounded_rect(pill_rect, radius, ColorRgba::from_rgb_u8(18, 24, 34, 0.84));
        canvas.stroke_rounded_rect(
            pill_rect,
            radius,
            ColorRgba::from_rgb_u8(76, 194, 255, 0.52),
            1.0 * s,
        );
        let text_inset = (10.0 * s).round() as i32;
        let text_rect = PhysicalRect::new(
            pill_rect.left + text_inset,
            pill_rect.top,
            (pill_rect.right - text_inset).max(pill_rect.left + 8),
            pill_rect.bottom,
        );
        canvas.draw_text(
            &text,
            text_rect,
            TextStyle {
                size_dip: 11.0 * s,
                weight: FontWeight::SemiBold,
                align: TextAlign::Center,
                vcenter: true,
                wrap: false,
                color: ColorRgba::from_rgb_u8(224, 242, 254, 0.96),
            },
        );
    }
}

/// 估算多语言提示文案像素宽度（供尺寸胶囊与底部提示条自适应宽度，零额外 DirectWrite 测量分配）
fn estimate_overlay_text_width(text: &str, scale: f32) -> f32 {
    let mut width = 0.0f32;
    for ch in text.chars() {
        if ch.is_ascii() {
            width += if matches!(ch, ' ' | '.' | ',' | ':' | 'i' | 'l' | 'I') {
                4.2
            } else {
                6.8
            };
        } else {
            width += 11.2;
        }
    }
    width * scale
}

impl OverlayWindowDelegate for ScreenshotOverlayView {
    fn frozen_image(&self) -> &BgraImage {
        &self.frozen
    }

    fn on_attached(&mut self, _hwnd_raw: isize, uia_prober: Option<AsyncUiaProber>) {
        self.uia_prober = uia_prober;
        if let (Some(prober), Some(target_hwnd)) =
            (self.uia_prober.as_ref(), self.last_frontmost_hwnd)
        {
            prober.request_probe(target_hwnd, self.cursor_virtual);
        }
    }

    fn on_paint(&mut self, canvas: &mut OverlayCanvas<'_>) {
        let vbounds = self.frozen.bounds();
        canvas.draw_full_frozen_desktop();
        // 方案 B 沉浸聚焦暗罩（50% 不透明度突出选区主体）
        canvas.fill_rect(vbounds, ColorRgba::from_rgb_u8(0, 0, 0, 0.50));

        // 未锁定选区时绘制当前显示器内的极淡全屏十字对齐参考线（18% 不透明度）
        if self.selection.phase() != SelectionPhase::Locked {
            let mon_bounds = self
                .monitor_at(self.cursor_virtual)
                .map_or(vbounds, |m| m.bounds);
            let guide_col = ColorRgba::from_rgb_u8(255, 255, 255, 0.18);
            canvas.draw_line(
                PhysicalPoint::new(mon_bounds.left, self.cursor_virtual.y),
                PhysicalPoint::new(mon_bounds.right, self.cursor_virtual.y),
                guide_col,
                1.0,
            );
            canvas.draw_line(
                PhysicalPoint::new(self.cursor_virtual.x, mon_bounds.top),
                PhysicalPoint::new(self.cursor_virtual.x, mon_bounds.bottom),
                guide_col,
                1.0,
            );
        }

        let active_rect = self.selection.active_rect();
        if let Some(rect) = active_rect {
            let s_cur = self.scale_at(self.cursor_virtual);
            let draft_item = self.editor.current_draft_item(s_cur);
            if self.selection.phase() == SelectionPhase::Locked {
                self.ensure_mosaic_preview(rect, s_cur);
            }

            if let Some((_, rev, ref mosaic_img)) = self.cached_mosaic_preview {
                canvas.draw_cached_bgra_patch(rev, mosaic_img, rect);
            } else {
                canvas.clear_cached_bgra_patch();
                canvas.draw_bright_frozen_region(rect);
            }

            if self.selection.phase() == SelectionPhase::Locked {
                canvas.draw_clipped_annotations(rect, self.editor.items(), draft_item.as_ref());
            }

            // 普通与快速截屏统一天蓝主题色；快速截屏采用双层对比虚线剪影轮廓进行区分
            let accent = ColorRgba::from_rgb_u8(76, 194, 255, 1.0);
            let s = self.scale_at(PhysicalPoint::new(rect.left, rect.top));
            if self.mode == CaptureMode::Quick {
                let backing_w = (2.4 * s).max(2.0);
                let dash_w = if self.selection.phase() == SelectionPhase::HoveringCandidate {
                    2.0 * s
                } else {
                    1.8 * s
                };
                canvas.stroke_rect(rect, ColorRgba::from_rgb_u8(0, 0, 0, 0.56), backing_w);
                canvas.stroke_dashed_rect(rect, accent, dash_w);
            } else {
                let outer_contrast =
                    PhysicalRect::new(rect.left - 1, rect.top - 1, rect.right + 1, rect.bottom + 1);
                canvas.stroke_rect(outer_contrast, ColorRgba::from_rgb_u8(0, 0, 0, 0.52), 1.0 * s);
                let border_w = if self.selection.phase() == SelectionPhase::HoveringCandidate {
                    2.0 * s
                } else {
                    1.5 * s
                };
                canvas.stroke_rect(rect, accent, border_w);
            }

            // 左上角自适应物理像素尺寸胶囊（去除闪电与冗余 px，快速模式使用虚线微边呼应）
            let badge_label = format!("{} × {}", rect.width(), rect.height());
            let badge_w = ((estimate_overlay_text_width(&badge_label, s) + 18.0 * s).round() as i32)
                .clamp((60.0 * s).round() as i32, (148.0 * s).round() as i32);
            let badge_h = (22.0 * s).round() as i32;
            let by = if rect.top - badge_h - 6 >= vbounds.top {
                rect.top - badge_h - 6
            } else {
                rect.top + 6
            };
            let size_badge = PhysicalRect::new(rect.left, by, rect.left + badge_w, by + badge_h);
            canvas.fill_rounded_rect(
                size_badge,
                4.5 * s,
                ColorRgba::from_rgb_u8(20, 22, 27, 0.92),
            );
            if self.mode == CaptureMode::Quick {
                canvas.stroke_dashed_rounded_rect(
                    size_badge,
                    4.5 * s,
                    ColorRgba::from_rgb_u8(76, 194, 255, 0.78),
                    1.0 * s,
                );
            } else {
                canvas.stroke_rounded_rect(
                    size_badge,
                    4.5 * s,
                    ColorRgba::from_rgb_u8(255, 255, 255, 0.18),
                    1.0 * s,
                );
            }
            canvas.draw_text(
                &badge_label,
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

            // 普通模式锁定选区后绘制方案 B L 型取景器角标、胶囊中点、共享悬浮工具栏与初态轻提示条
            if self.mode == CaptureMode::Normal && self.selection.phase() == SelectionPhase::Locked {
                Self::paint_viewfinder_handles(canvas, rect, s);

                let loc_rc = self.pin_manager.borrow().locale();
                let loc = loc_rc.borrow();
                self.toolbar.paint(
                    canvas,
                    rect,
                    &self.monitors,
                    &self.editor,
                    &loc,
                    self.pin_hotkey,
                );
                if self.show_locked_hint {
                    self.paint_locked_bottom_hint(canvas, rect);
                }
            } else {
                self.toolbar.clear_layout();
            }
        } else {
            self.toolbar.clear_layout();
        }

        // 非默认持久化分组在屏顶呈现极轻防呆胶囊（避免忘切回默认组导致杂图误存）
        self.paint_active_group_pill(canvas);

        // 未锁定选区，或锁定后拖拽控制柄/四边精调时自动联动显示像素放大镜
        if self.selection.phase() != SelectionPhase::Locked || self.selection.is_resizing() {
            self.paint_magnifier(canvas);
        }
    }

    fn on_mouse_move(&mut self, virtual_pt: PhysicalPoint) -> (OverlayResponse, OverlayCursor) {
        if self.toolbar.is_dragging_slider() {
            self.cursor_virtual = virtual_pt;
            if let Some(th) = self.toolbar.update_slider_drag(virtual_pt) {
                if self.editor.thickness() != th {
                    self.editor.set_thickness(th);
                    return (OverlayResponse::Repaint, OverlayCursor::Hand);
                }
            }
            return (OverlayResponse::None, OverlayCursor::Hand);
        }

        // 忽略方向键 sync_cursor_pos 触发的同坐标合成 WM_MOUSEMOVE，避免无效重绘与清空取色 Toast
        if virtual_pt == self.cursor_virtual {
            return (OverlayResponse::None, self.resolve_cursor(virtual_pt));
        }

        let prev_pt = self.cursor_virtual;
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

        // 框选拖拽新选区期间按住 Space 平移整个选区（Photoshop/Figma 同款体验）
        if self.space_panning && matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. })
        {
            let dx = virtual_pt.x - prev_pt.x;
            let dy = virtual_pt.y - prev_pt.y;
            let changed = self.selection.pan_dragging_new(dx, dy, prev_pt);
            return (
                if changed {
                    OverlayResponse::Repaint
                } else {
                    OverlayResponse::None
                },
                OverlayCursor::SizeAll,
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
            self.refresh_hover_candidates();
            if let (Some(prober), Some(target_hwnd)) =
                (self.uia_prober.as_ref(), self.last_frontmost_hwnd)
            {
                prober.request_probe(target_hwnd, virtual_pt);
            }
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

        if let Some(th) = self.toolbar.begin_slider_drag(virtual_pt) {
            self.show_locked_hint = false;
            self.editor.set_thickness(th);
            return OverlayResponse::Repaint;
        }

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
            self.show_locked_hint = false;
            self.adjusting_selection = self.selection.begin_pointer_down(virtual_pt, hr);
            return OverlayResponse::Repaint;
        }

        if hit == SelectionHit::InsideBody {
            self.show_locked_hint = false;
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
        self.space_panning = false;

        if self.toolbar.end_slider_drag() {
            return OverlayResponse::Repaint;
        }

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
            let was_dragging_new = matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. });
            self.selection.end_pointer_up(virtual_pt);
            self.adjusting_selection = false;
            self.cached_mosaic_preview = None;

            if was_dragging_new && self.selection.phase() == SelectionPhase::Locked {
                self.show_locked_hint = true;
            }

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
        self.stop_key_move();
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
            self.space_panning = false;
            self.show_locked_hint = true;
            self.selection.reset_to_hover();
            self.refresh_hover_candidates();
            return OverlayResponse::Repaint;
        }
        OverlayResponse::CloseSession
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers, is_repeat: bool) -> OverlayResponse {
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
            self.stop_key_move();
            return self.finish_and_pin_selection();
        }

        // 标注工具激活（大小滑块可见）且非文字输入态时，左右方向键逐级微调滑块大小
        if self.selection.phase() == SelectionPhase::Locked
            && !self.selection.is_resizing()
            && self.editor.active_tool().is_some()
            && !mods.ctrl
            && !mods.alt
            && !mods.win
            && (vk == VK_LEFT || vk == VK_RIGHT)
        {
            self.show_locked_hint = false;
            let delta = if vk == VK_LEFT { -1 } else { 1 };
            return if self.editor.adjust_thickness(delta) {
                OverlayResponse::Repaint
            } else {
                OverlayResponse::None
            };
        }

        // 悬停/拖拽新选区/拖柄缩放/锁定选区（未选工具）：上下左右键点按 1px、长按平滑加速微调截屏坐标或选区
        if !mods.ctrl && !mods.alt && !mods.win {
            if let Some(dir) = vk_to_move_direction(vk) {
                let locked_idle = self.selection.phase() == SelectionPhase::Locked
                    && !self.selection.is_resizing();
                if locked_idle {
                    self.show_locked_hint = false;
                }
                if !self.key_move.is_active() {
                    if let Some(h) = self.overlay_handle() {
                        self.key_move.set_frame_ms(h.recommended_key_move_frame_ms());
                    }
                }
                self.key_move_shift_resize = locked_idle && mods.shift;
                let now_us = self.now_us();
                let ((dx, dy), next_timer) =
                    self.key_move.on_key_down(dir, is_repeat, false, now_us);
                let (changed, bx, by) = self.apply_overlay_key_delta(dx, dy);
                if bx || by {
                    self.key_move.clear_blocked_axis(bx, by);
                }
                if let Some(h) = self.overlay_handle() {
                    h.set_key_move_timer(next_timer);
                }
                return if changed {
                    OverlayResponse::Repaint
                } else {
                    OverlayResponse::None
                };
            }
        }

        match vk {
            VK_TAB if !mods.ctrl && !mods.alt && !mods.win => {
                let next_id = {
                    let st_rc = self.pin_manager.borrow().group_store();
                    let next = st_rc.borrow_mut().cycle_active_group();
                    next.id
                };
                self.pin_manager
                    .borrow_mut()
                    .on_active_group_switched(&next_id);
                OverlayResponse::Repaint
            }
            VK_ESCAPE => {
                self.stop_key_move();
                OverlayResponse::CloseSession
            }
            VK_RETURN if self.selection.phase() == SelectionPhase::Locked => {
                self.stop_key_move();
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
                self.stop_key_move();
                self.finish_and_save_png()
            }
            VK_SPACE if matches!(self.selection.phase(), SelectionPhase::DraggingNew { .. }) => {
                if !self.space_panning {
                    self.space_panning = true;
                    return OverlayResponse::Repaint;
                }
                OverlayResponse::None
            }
            VK_SHIFT
                if self.selection.phase() != SelectionPhase::Locked
                    || self.selection.is_resizing() =>
            {
                if !self.shift_held {
                    self.shift_held = true;
                    self.color_format_rgb = !self.color_format_rgb;
                    self.copied_hex_toast = None;
                    return OverlayResponse::Repaint;
                }
                OverlayResponse::None
            }
            VK_C if !mods.ctrl
                && (self.selection.phase() != SelectionPhase::Locked
                    || self.selection.is_resizing()) =>
            {
                if let Some(rgb) = self.frozen.pixel_at_virtual(self.cursor_virtual) {
                    let val = if self.color_format_rgb {
                        format!("rgb({})", rgb.to_rgb_label())
                    } else {
                        rgb.to_hex()
                    };
                    if write_text_to_clipboard(None, &val).is_ok() {
                        let loc_rc = self.pin_manager.borrow().locale();
                        let loc = loc_rc.borrow();
                        self.copied_hex_toast = Some(loc.fmt1(TextKey::OverlayCopiedHex, &val));
                    }
                }
                OverlayResponse::Repaint
            }
            _ => OverlayResponse::None,
        }
    }

    fn on_key_up(&mut self, vk: u32, _mods: KeyModifiers) -> OverlayResponse {
        if vk == VK_SHIFT {
            self.shift_held = false;
            self.key_move_shift_resize = false;
        }
        if vk == VK_SPACE && self.space_panning {
            self.space_panning = false;
            return OverlayResponse::Repaint;
        }
        if let Some(dir) = vk_to_move_direction(vk) {
            let now_us = self.now_us();
            let next_timer = self.key_move.on_key_up(dir, now_us);
            if let Some(h) = self.overlay_handle() {
                h.set_key_move_timer(next_timer);
            }
        }
        OverlayResponse::None
    }

    fn on_key_move_timer(&mut self, live_arrow_mask: u8) -> OverlayResponse {
        if self.editor.is_text_editing() {
            self.stop_key_move();
            return OverlayResponse::None;
        }
        let now_us = self.now_us();
        let ((dx, dy), next_timer) = self.key_move.on_timer(live_arrow_mask, now_us);
        let (changed, bx, by) = self.apply_overlay_key_delta(dx, dy);
        if bx || by {
            self.key_move.clear_blocked_axis(bx, by);
        }
        if let Some(h) = self.overlay_handle() {
            h.set_key_move_timer(next_timer);
        }
        if changed {
            OverlayResponse::Repaint
        } else {
            OverlayResponse::None
        }
    }

    fn on_focus_lost(&mut self) -> OverlayResponse {
        self.stop_key_move();
        OverlayResponse::None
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
            let next = prober.latest_candidates();
            if next != self.latest_uia_chain {
                let prev_rect = self.selection.active_rect();
                self.latest_uia_chain = next;
                self.refresh_hover_candidates();
                if self.selection.active_rect() != prev_rect {
                    return OverlayResponse::Repaint;
                }
            }
        }
        OverlayResponse::None
    }

    fn on_closed(&mut self) {
        // 先彻底释放非导出必需的探测线程、马赛克缓存与窗口树（此时 51 MB GPU 遮罩表面已由宿主先一步释放）
        self.uia_prober = None;
        self.cached_mosaic_preview = None;
        self.window_nodes.clear();
        self.window_nodes.shrink_to_fit();
        self.latest_uia_chain = None;
        *self.active_slot.borrow_mut() = None;

        if let Some(pending) = self.pending_export.take() {
            self.run_deferred_export(pending);
        }

        self.release_frozen_pixels();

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
