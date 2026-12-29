//! 桌面贴图交互会话与共享浮动图像处理工具栏编排（PinSession）
//!
//! @description 管理单张桌面贴图的拖拽、滚轮缩放、透明度、鼠标穿透、非破坏性 7 类标注编辑与
//!              右键触发的独立透明浮动工具栏（严格遵守单线程 RefCell 非重入借用安全与零内存泄露）
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use ergonkit_core::common::{
    Clock, DipPoint, ErgonResult, LogDomain, LogLevel, PhysicalPoint, PhysicalRect, PhysicalSize,
};
use ergonkit_core::screenshot::{
    AnnotationEditor, AnnotationTool, BgraImage, PinTransformState, ToolbarAction, ToolbarLayout,
    ToolbarMode,
};
use ergonkit_platform::diagnostics::AsyncLogger;
use ergonkit_platform::graphics::{compose_annotated_image, Canvas2D};
use ergonkit_platform::win32::{
    create_floating_toolbar_window, create_pin_window, enumerate_monitors, FloatingToolbarDelegate,
    FloatingToolbarHandle, KeyModifiers, OverlayCursor, PinMenuCommand, PinMenuState,
    PinRenderContext, PinResponse, PinWindowDelegate, PinWindowHandle, SystemClock,
    ToolbarResponse,
};
use ergonkit_ui::widgets::paint_annotation_toolbar;

use super::pin_manager::PinWindowManager;

const VK_BACK: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_C: u32 = 0x43;
const VK_S: u32 = 0x53;
const VK_Y: u32 = 0x59;
const VK_Z: u32 = 0x5A;

struct PinSessionState {
    pin_id: u64,
    base_image: BgraImage,
    transform: PinTransformState,
    editor: AnnotationEditor,
    cached_mosaic: Option<(u64, BgraImage)>,
    dragging_window: Option<(PhysicalPoint, PhysicalPoint)>,
    pin_handle: Option<PinWindowHandle>,
    toolbar_handle: Option<FloatingToolbarHandle>,
    toolbar_layout: Option<ToolbarLayout>,
    mgr: Weak<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
}

impl PinSessionState {
    fn new(
        pin_id: u64,
        mut image: BgraImage,
        origin: PhysicalPoint,
        mgr: Weak<RefCell<PinWindowManager>>,
        logger: AsyncLogger,
    ) -> Self {
        // 贴图内部统一以 (0, 0) 为原图局部坐标原点，确保缩放、拖拽与跨屏后标注坐标恒定不变
        image.origin = PhysicalPoint::new(0, 0);
        let transform = PinTransformState::new(origin, PhysicalSize::new(image.width, image.height));
        Self {
            pin_id,
            base_image: image,
            transform,
            editor: AnnotationEditor::new(),
            cached_mosaic: None,
            dragging_window: None,
            pin_handle: None,
            toolbar_handle: None,
            toolbar_layout: None,
            mgr,
            logger,
        }
    }

    fn client_to_image(&self, client_pt: PhysicalPoint) -> PhysicalPoint {
        let cur = self.transform.current_size();
        let ix = ((client_pt.x as f64) * f64::from(self.base_image.width)
            / f64::from(cur.width.max(1)))
        .round() as i32;
        let iy = ((client_pt.y as f64) * f64::from(self.base_image.height)
            / f64::from(cur.height.max(1)))
        .round() as i32;
        PhysicalPoint::new(
            ix.clamp(0, self.base_image.width as i32),
            iy.clamp(0, self.base_image.height as i32),
        )
    }

    /// 返回 `(最新工具栏虚拟包围盒, 内部主/子栏相对布局是否发生变化需要重绘)`
    fn recompute_toolbar_layout(&mut self) -> Option<(PhysicalRect, bool)> {
        let prev_shape = self
            .toolbar_layout
            .as_ref()
            .map(|l| (l.main_bar_local, l.sub_bar_local, l.scale));
        let monitors = enumerate_monitors();
        let layout = ToolbarLayout::compute(
            ToolbarMode::PinEdit,
            self.transform.bounds(),
            &monitors,
            self.editor.active_tool(),
            self.editor.color_index(),
            self.editor.thickness(),
            self.editor.can_undo(),
            self.editor.can_redo(),
        );
        let next_shape = (layout.main_bar_local, layout.sub_bar_local, layout.scale);
        let shape_changed = prev_shape != Some(next_shape);
        let bounds = layout.bounds_virtual;
        self.toolbar_layout = Some(layout);
        Some((bounds, shape_changed))
    }

    fn refresh_mosaic_cache(&mut self) {
        if !self.editor.has_committed_mosaic() && !self.editor.has_draft_mosaic() {
            self.cached_mosaic = None;
            return;
        }
        let rev = if self.editor.has_draft_mosaic() {
            u64::MAX
        } else {
            self.editor.mosaic_revision()
        };
        if rev != u64::MAX && self.cached_mosaic.as_ref().is_some_and(|(r, _)| *r == rev) {
            return;
        }
        self.cached_mosaic = self
            .editor
            .build_mosaic_image(&self.base_image, self.base_image.bounds(), 1.0)
            .map(|img| (rev, img));
    }

    fn build_export_image(&mut self) -> ErgonResult<BgraImage> {
        self.editor.commit_text_draft(1.0);
        compose_annotated_image(&self.base_image, self.editor.items())
    }

    fn resolve_cursor(&self) -> OverlayCursor {
        if self.toolbar_handle.is_some() {
            match self.editor.active_tool() {
                None => OverlayCursor::SizeAll,
                Some(AnnotationTool::Text) => OverlayCursor::IBeam,
                Some(_) => OverlayCursor::Cross,
            }
        } else {
            OverlayCursor::SizeAll
        }
    }
}

/// 为指定贴图创建代理驱动的原生窗口会话
pub fn spawn_pin_session_window(
    pin_id: u64,
    image: BgraImage,
    origin: PhysicalPoint,
    mgr: Weak<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
) -> ErgonResult<PinWindowHandle> {
    let state = Rc::new(RefCell::new(PinSessionState::new(
        pin_id, image, origin, mgr, logger,
    )));
    let controller = Box::new(PinWindowController { state });
    create_pin_window(pin_id, controller)
}

struct PinWindowController {
    state: Rc<RefCell<PinSessionState>>,
}

impl PinWindowController {
    fn open_or_close_toolbar(&mut self) -> PinResponse {
        // 先检查是否已展开工具栏：展开则直接收起销毁
        let existing_tb = {
            let mut s = self.state.borrow_mut();
            if let Some(tb) = s.toolbar_handle.take() {
                s.editor.commit_text_draft(1.0);
                s.editor.set_active_tool(None);
                s.toolbar_layout = None;
                Some((tb, s.pin_id, s.logger.clone()))
            } else {
                None
            }
        };
        if let Some((tb, pid, logger)) = existing_tb {
            tb.close();
            logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("pin_toolbar_hidden id={pid}"),
            );
            return PinResponse::Repaint;
        }

        // 未展开：计算位于贴图下方的防出屏布局并按需创建独立透明浮动工具栏窗口
        let prep = {
            let mut s = self.state.borrow_mut();
            if s.transform.click_through {
                return PinResponse::None;
            }
            let Some(pin_h) = s.pin_handle else {
                return PinResponse::None;
            };
            let bounds = s
                .recompute_toolbar_layout()
                .map(|(b, _)| b)
                .unwrap_or_default();
            (pin_h, bounds, s.pin_id, s.logger.clone())
        };
        let (pin_h, bounds, pid, logger) = prep;

        let tb_delegate = Box::new(PinToolbarController {
            state: Rc::downgrade(&self.state),
            hovered: None,
        });
        match create_floating_toolbar_window(Some(pin_h.raw_hwnd()), bounds, tb_delegate) {
            Ok(tb_handle) => {
                self.state.borrow_mut().toolbar_handle = Some(tb_handle);
                pin_h.focus();
                logger.log(
                    LogLevel::Info,
                    LogDomain::Pin,
                    &format!(
                        "pin_toolbar_shown id={pid} bounds=({},{},{}x{})",
                        bounds.left,
                        bounds.top,
                        bounds.width(),
                        bounds.height()
                    ),
                );
                PinResponse::Repaint
            }
            Err(e) => {
                self.state.borrow_mut().toolbar_layout = None;
                logger.log(
                    LogLevel::Error,
                    LogDomain::Pin,
                    &format!("pin_toolbar_create_failed id={pid} err={e}"),
                );
                PinResponse::None
            }
        }
    }

    fn sync_toolbar_after_geometry_change(&self) {
        let update = {
            let mut s = self.state.borrow_mut();
            if let Some(tb) = s.toolbar_handle {
                s.recompute_toolbar_layout()
                    .map(|(bounds, shape_changed)| (tb, bounds, shape_changed))
            } else {
                None
            }
        };
        // 必须在释放 RefCell 借用后再调用 set_bounds（内部可能重绘回调 on_paint）
        if let Some((tb, bounds, shape_changed)) = update {
            tb.set_bounds(bounds);
            if shape_changed {
                tb.request_repaint();
            }
        }
    }

    fn sync_toolbar_after_editor_change(&self) {
        let update = {
            let mut s = self.state.borrow_mut();
            if let Some(tb) = s.toolbar_handle {
                let bounds = s.recompute_toolbar_layout().map(|(b, _)| b);
                Some((tb, bounds))
            } else {
                None
            }
        };
        if let Some((tb, Some(bounds))) = update {
            tb.set_bounds(bounds);
            tb.request_repaint();
        }
    }

    fn perform_copy(&self) {
        let export = {
            let mut s = self.state.borrow_mut();
            let Some(pin_h) = s.pin_handle else {
                return;
            };
            let img = s.build_export_image();
            (pin_h, img, s.pin_id, s.editor.items().len(), s.logger.clone())
        };
        let (pin_h, img_res, pid, ann_count, logger) = export;
        match img_res {
            Ok(img) => {
                if let Err(e) = pin_h.copy_image_to_clipboard(&img) {
                    logger.log(
                        LogLevel::Error,
                        LogDomain::Pin,
                        &format!("pin_copy_failed id={pid} err={e}"),
                    );
                } else {
                    logger.log(
                        LogLevel::Info,
                        LogDomain::Pin,
                        &format!(
                            "pin_copied id={pid} size={}x{} annotations={ann_count}",
                            img.width, img.height
                        ),
                    );
                }
            }
            Err(e) => {
                logger.log(
                    LogLevel::Error,
                    LogDomain::Pin,
                    &format!("pin_compose_failed id={pid} err={e}"),
                );
            }
        }
    }

    fn perform_save_png(&self) {
        let export = {
            let mut s = self.state.borrow_mut();
            let Some(pin_h) = s.pin_handle else {
                return;
            };
            let img = s.build_export_image();
            (pin_h, img, s.pin_id, s.logger.clone())
        };
        // 模态保存对话框会运行嵌套消息泵，必须确保 RefCell 借用已完全释放
        let (pin_h, img_res, pid, logger) = export;
        let Ok(img) = img_res else {
            return;
        };
        let stamp = SystemClock::new().local_datetime().format_file_stamp();
        let default_name = format!("Ergonkit_Pin_{stamp}.png");
        match pin_h.prompt_save_png(&default_name, &img) {
            Ok(Some(path)) => {
                logger.log(
                    LogLevel::Info,
                    LogDomain::Pin,
                    &format!("pin_saved id={pid} path={}", path.display()),
                );
            }
            Ok(None) => {}
            Err(e) => {
                logger.log(
                    LogLevel::Error,
                    LogDomain::Pin,
                    &format!("pin_save_failed id={pid} err={e}"),
                );
            }
        }
    }
}

impl PinWindowDelegate for PinWindowController {
    fn with_base_image(&self, f: &mut dyn FnMut(&BgraImage)) {
        let s = self.state.borrow();
        f(&s.base_image);
    }

    fn initial_geometry(&self) -> (PhysicalPoint, PhysicalSize) {
        let s = self.state.borrow();
        (s.transform.origin, s.transform.current_size())
    }

    fn on_attached(&mut self, handle: PinWindowHandle) {
        self.state.borrow_mut().pin_handle = Some(handle);
    }

    fn on_paint(&mut self, ctx: &mut PinRenderContext<'_>) {
        let mut s = self.state.borrow_mut();
        s.refresh_mosaic_cache();
        let draft = s.editor.current_draft_item(1.0);
        let scale_pct = s.transform.scale_percent;
        let click_through = s.transform.click_through;
        let toolbar_visible = s.toolbar_handle.is_some();
        let mosaic_opt = s.cached_mosaic.as_ref().map(|(rev, img)| (*rev, img));
        ctx.draw_frame(
            scale_pct,
            click_through,
            toolbar_visible,
            mosaic_opt,
            s.editor.items(),
            draft.as_ref(),
        );
    }

    fn on_mouse_move(
        &mut self,
        client_pt: PhysicalPoint,
        screen_pt: PhysicalPoint,
    ) -> (PinResponse, OverlayCursor) {
        enum MoveAction {
            Redraw(OverlayCursor),
            DragPin {
                handle: PinWindowHandle,
                new_origin: PhysicalPoint,
                toolbar: Option<(FloatingToolbarHandle, PhysicalRect, bool)>,
            },
            Idle(OverlayCursor),
        }

        let action = {
            let mut s = self.state.borrow_mut();
            if s.editor.is_drawing_pointer() {
                let img_pt = s.client_to_image(client_pt);
                let changed = s.editor.update_pointer(img_pt);
                if changed {
                    MoveAction::Redraw(OverlayCursor::Cross)
                } else {
                    MoveAction::Idle(OverlayCursor::Cross)
                }
            } else if let Some((start_cur, start_origin)) = s.dragging_window {
                let nx = start_origin.x + (screen_pt.x - start_cur.x);
                let ny = start_origin.y + (screen_pt.y - start_cur.y);
                let new_origin = PhysicalPoint::new(nx, ny);
                s.transform.origin = new_origin;
                let toolbar = if let Some(tb) = s.toolbar_handle {
                    s.recompute_toolbar_layout().map(|(b, ch)| (tb, b, ch))
                } else {
                    None
                };
                if let Some(handle) = s.pin_handle {
                    MoveAction::DragPin {
                        handle,
                        new_origin,
                        toolbar,
                    }
                } else {
                    MoveAction::Idle(OverlayCursor::SizeAll)
                }
            } else {
                MoveAction::Idle(s.resolve_cursor())
            }
        };

        match action {
            MoveAction::Redraw(cur) => (PinResponse::Repaint, cur),
            MoveAction::DragPin {
                handle,
                new_origin,
                toolbar,
            } => {
                handle.set_position(new_origin);
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    tb.set_bounds(bounds);
                    if shape_changed {
                        tb.request_repaint();
                    }
                }
                (PinResponse::None, OverlayCursor::SizeAll)
            }
            MoveAction::Idle(cur) => (PinResponse::None, cur),
        }
    }

    fn on_left_down(&mut self, client_pt: PhysicalPoint, screen_pt: PhysicalPoint) -> PinResponse {
        let mut need_tb_sync = false;
        let resp = {
            let mut s = self.state.borrow_mut();
            if s.toolbar_handle.is_some() && s.editor.active_tool().is_some() {
                let img_pt = s.client_to_image(client_pt);
                let prev_count = s.editor.items().len();
                s.editor.begin_pointer(img_pt, 1.0);
                if s.editor.items().len() != prev_count {
                    need_tb_sync = true;
                }
                PinResponse::Repaint
            } else {
                s.dragging_window = Some((screen_pt, s.transform.origin));
                PinResponse::None
            }
        };
        if need_tb_sync {
            self.sync_toolbar_after_editor_change();
        }
        resp
    }

    fn on_left_up(&mut self, _client_pt: PhysicalPoint, _screen_pt: PhysicalPoint) -> PinResponse {
        let (resp, need_tb_sync) = {
            let mut s = self.state.borrow_mut();
            s.dragging_window = None;
            if s.editor.end_pointer(1.0) {
                (PinResponse::Repaint, true)
            } else {
                (PinResponse::None, false)
            }
        };
        if need_tb_sync {
            self.sync_toolbar_after_editor_change();
        }
        resp
    }

    fn on_left_double_click(&mut self, _client_pt: PhysicalPoint) -> PinResponse {
        let toolbar_open = self.state.borrow().toolbar_handle.is_some();
        if toolbar_open {
            // 工具栏展开期间禁止双击误关贴图，防止连点标注时意外丢失编辑成果
            PinResponse::None
        } else {
            PinResponse::ClosePin
        }
    }

    fn on_right_up(&mut self) -> (PinResponse, Option<PinMenuState>) {
        let (committed, menu_state) = {
            let mut s = self.state.borrow_mut();
            let committed = s.editor.commit_text_draft(1.0);
            let menu = PinMenuState {
                toolbar_visible: s.toolbar_handle.is_some(),
                scale_percent: s.transform.scale_percent,
                opacity_percent: s.transform.opacity_percent,
                click_through: s.transform.click_through,
            };
            (committed, menu)
        };
        if committed {
            self.sync_toolbar_after_editor_change();
        }
        (
            if committed {
                PinResponse::Repaint
            } else {
                PinResponse::None
            },
            Some(menu_state),
        )
    }

    fn on_menu_command(&mut self, cmd: PinMenuCommand) -> PinResponse {
        match cmd {
            PinMenuCommand::ToggleToolbar => self.open_or_close_toolbar(),
            PinMenuCommand::CopyImage => {
                self.perform_copy();
                PinResponse::None
            }
            PinMenuCommand::SavePng => {
                self.perform_save_png();
                PinResponse::None
            }
            PinMenuCommand::ResetScale100 => {
                let geom = {
                    let mut s = self.state.borrow_mut();
                    if s.transform.reset_scale_100() {
                        s.pin_handle
                            .map(|h| (h, s.transform.origin, s.transform.current_size()))
                    } else {
                        None
                    }
                };
                if let Some((h, origin, size)) = geom {
                    h.set_geometry(origin, size);
                    self.sync_toolbar_after_geometry_change();
                }
                PinResponse::None
            }
            PinMenuCommand::SetOpacity(pct) => {
                let upd = {
                    let mut s = self.state.borrow_mut();
                    if s.transform.set_opacity(pct) {
                        s.pin_handle.map(|h| (h, s.transform.layered_alpha_u8()))
                    } else {
                        None
                    }
                };
                if let Some((h, alpha)) = upd {
                    h.set_opacity_alpha(alpha);
                }
                PinResponse::None
            }
            PinMenuCommand::ToggleClickThrough => {
                let (pin_h, next, pid, mgr_weak, tb_to_close) = {
                    let mut s = self.state.borrow_mut();
                    let next = !s.transform.click_through;
                    s.transform.click_through = next;
                    let tb = if next {
                        s.editor.commit_text_draft(1.0);
                        s.editor.set_active_tool(None);
                        s.toolbar_layout = None;
                        s.toolbar_handle.take()
                    } else {
                        None
                    };
                    (s.pin_handle, next, s.pin_id, s.mgr.clone(), tb)
                };
                if let Some(tb) = tb_to_close {
                    tb.close();
                }
                if let Some(h) = pin_h {
                    h.set_click_through(next);
                }
                if let Some(mgr) = mgr_weak.upgrade() {
                    mgr.borrow_mut().on_pin_click_through_changed(pid, next);
                }
                PinResponse::Repaint
            }
            PinMenuCommand::ClosePin => PinResponse::ClosePin,
            PinMenuCommand::CloseAllPins => {
                let mgr_opt = self.state.borrow().mgr.upgrade();
                if let Some(mgr) = mgr_opt {
                    mgr.borrow().close_all();
                }
                PinResponse::None
            }
        }
    }

    fn on_mouse_wheel(
        &mut self,
        steps: i32,
        ctrl_down: bool,
        screen_pt: PhysicalPoint,
    ) -> PinResponse {
        if ctrl_down {
            let upd = {
                let mut s = self.state.borrow_mut();
                if s.transform.adjust_opacity(steps) {
                    s.pin_handle.map(|h| (h, s.transform.layered_alpha_u8()))
                } else {
                    None
                }
            };
            if let Some((h, alpha)) = upd {
                h.set_opacity_alpha(alpha);
            }
        } else {
            let geom = {
                let mut s = self.state.borrow_mut();
                if s.transform.zoom_around(steps, screen_pt) {
                    s.pin_handle
                        .map(|h| (h, s.transform.origin, s.transform.current_size()))
                } else {
                    None
                }
            };
            if let Some((h, origin, size)) = geom {
                h.set_geometry(origin, size);
                self.sync_toolbar_after_geometry_change();
            }
        }
        PinResponse::None
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> PinResponse {
        // 1. 文字输入态优先拦截
        let text_state = {
            let mut s = self.state.borrow_mut();
            if s.editor.is_text_editing() {
                match vk {
                    VK_ESCAPE => {
                        s.editor.cancel_text_draft();
                        Some((PinResponse::Repaint, false))
                    }
                    VK_RETURN => {
                        s.editor.commit_text_draft(1.0);
                        Some((PinResponse::Repaint, true))
                    }
                    VK_BACK => {
                        s.editor.backspace_text();
                        Some((PinResponse::Repaint, false))
                    }
                    _ => Some((PinResponse::None, false)),
                }
            } else {
                None
            }
        };
        if let Some((resp, sync_tb)) = text_state {
            if sync_tb {
                self.sync_toolbar_after_editor_change();
            }
            return resp;
        }

        // 2. 常规快捷键与渐进式 Esc 回退（取消工具 → 收起工具栏 → 关闭贴图）
        match vk {
            VK_ESCAPE => {
                let step = {
                    let mut s = self.state.borrow_mut();
                    if s.editor.active_tool().is_some() {
                        s.editor.set_active_tool(None);
                        1u8
                    } else if let Some(tb) = s.toolbar_handle.take() {
                        s.toolbar_layout = None;
                        drop(s);
                        tb.close();
                        return PinResponse::Repaint;
                    } else {
                        2u8
                    }
                };
                if step == 1 {
                    self.sync_toolbar_after_editor_change();
                    PinResponse::Repaint
                } else {
                    PinResponse::ClosePin
                }
            }
            VK_Z if mods.ctrl => {
                let changed = self.state.borrow_mut().editor.undo();
                if changed {
                    self.sync_toolbar_after_editor_change();
                    PinResponse::Repaint
                } else {
                    PinResponse::None
                }
            }
            VK_Y if mods.ctrl => {
                let changed = self.state.borrow_mut().editor.redo();
                if changed {
                    self.sync_toolbar_after_editor_change();
                    PinResponse::Repaint
                } else {
                    PinResponse::None
                }
            }
            VK_C if mods.ctrl => {
                self.perform_copy();
                PinResponse::None
            }
            VK_S if mods.ctrl => {
                self.perform_save_png();
                PinResponse::None
            }
            _ => PinResponse::None,
        }
    }

    fn on_char(&mut self, ch: char) -> PinResponse {
        if self.state.borrow_mut().editor.push_text_char(ch) {
            PinResponse::Repaint
        } else {
            PinResponse::None
        }
    }

    fn on_external_click_through_changed(&mut self, enabled: bool) {
        let tb_to_close = {
            let mut s = self.state.borrow_mut();
            s.transform.click_through = enabled;
            if enabled {
                s.editor.commit_text_draft(1.0);
                s.editor.set_active_tool(None);
                s.toolbar_layout = None;
                s.toolbar_handle.take()
            } else {
                None
            }
        };
        if let Some(tb) = tb_to_close {
            tb.close();
        }
    }

    fn on_destroyed(&mut self) {
        let (pid, tb_to_close, mgr_opt) = {
            let mut s = self.state.borrow_mut();
            let tb = s.toolbar_handle.take();
            s.toolbar_layout = None;
            s.cached_mosaic = None;
            s.base_image.pixels.clear();
            s.base_image.pixels.shrink_to_fit();
            (s.pin_id, tb, s.mgr.upgrade())
        };
        if let Some(tb) = tb_to_close {
            tb.close();
        }
        if let Some(mgr) = mgr_opt {
            mgr.borrow_mut().on_pin_destroyed(pid);
        }
    }
}

/// 附着在桌面贴图下方的浮动工具栏控制器（直接复用共享 `paint_annotation_toolbar`）
struct PinToolbarController {
    state: Weak<RefCell<PinSessionState>>,
    hovered: Option<ToolbarAction>,
}

impl FloatingToolbarDelegate for PinToolbarController {
    fn on_paint(&mut self, canvas: &mut dyn Canvas2D, _width_px: u32, _height_px: u32) {
        let Some(rc) = self.state.upgrade() else {
            return;
        };
        let s = rc.borrow();
        if let Some(layout) = s.toolbar_layout.as_ref() {
            paint_annotation_toolbar(canvas, layout, self.hovered);
        }
    }

    fn on_mouse_move(&mut self, local_pt: DipPoint) -> (bool, bool) {
        let Some(rc) = self.state.upgrade() else {
            return (false, false);
        };
        let next = rc
            .borrow()
            .toolbar_layout
            .as_ref()
            .and_then(|l| l.hit_test_local(local_pt));
        let interactive = next.is_some();
        if next != self.hovered {
            self.hovered = next;
            (true, interactive)
        } else {
            (false, interactive)
        }
    }

    fn on_mouse_leave(&mut self) -> bool {
        self.hovered.take().is_some()
    }

    fn on_left_down(&mut self, _local_pt: DipPoint) -> bool {
        false
    }

    fn on_left_up(&mut self, local_pt: DipPoint) -> ToolbarResponse {
        let Some(rc) = self.state.upgrade() else {
            return ToolbarResponse::CloseToolbar;
        };
        let action = rc
            .borrow()
            .toolbar_layout
            .as_ref()
            .and_then(|l| l.hit_test_local(local_pt));
        let Some(act) = action else {
            return ToolbarResponse::None;
        };

        match act {
            ToolbarAction::SelectTool(tool) => {
                let (pin_h, bounds) = {
                    let mut s = rc.borrow_mut();
                    s.editor.commit_text_draft(1.0);
                    s.editor.toggle_tool(tool);
                    let b = s.recompute_toolbar_layout().map(|(rect, _)| rect);
                    (s.pin_handle, b)
                };
                if let Some(h) = pin_h {
                    h.repaint();
                }
                match bounds {
                    Some(b) => ToolbarResponse::ResizeAndRepaint(b),
                    None => ToolbarResponse::Repaint,
                }
            }
            ToolbarAction::SelectColor(idx) => {
                let pin_h = {
                    let mut s = rc.borrow_mut();
                    s.editor.set_color_index(idx);
                    let _ = s.recompute_toolbar_layout();
                    s.pin_handle
                };
                if let Some(h) = pin_h {
                    h.repaint();
                }
                ToolbarResponse::Repaint
            }
            ToolbarAction::SelectThickness(th) => {
                let pin_h = {
                    let mut s = rc.borrow_mut();
                    s.editor.set_thickness(th);
                    let _ = s.recompute_toolbar_layout();
                    s.pin_handle
                };
                if let Some(h) = pin_h {
                    h.repaint();
                }
                ToolbarResponse::Repaint
            }
            ToolbarAction::Undo => {
                let pin_h = {
                    let mut s = rc.borrow_mut();
                    s.editor.commit_text_draft(1.0);
                    let changed = s.editor.undo();
                    let _ = s.recompute_toolbar_layout();
                    if changed { s.pin_handle } else { None }
                };
                if let Some(h) = pin_h {
                    h.repaint();
                }
                ToolbarResponse::Repaint
            }
            ToolbarAction::Redo => {
                let pin_h = {
                    let mut s = rc.borrow_mut();
                    s.editor.commit_text_draft(1.0);
                    let changed = s.editor.redo();
                    let _ = s.recompute_toolbar_layout();
                    if changed { s.pin_handle } else { None }
                };
                if let Some(h) = pin_h {
                    h.repaint();
                }
                ToolbarResponse::Repaint
            }
            ToolbarAction::CopyImage => {
                let export = {
                    let mut s = rc.borrow_mut();
                    let Some(pin_h) = s.pin_handle else {
                        return ToolbarResponse::None;
                    };
                    let img = s.build_export_image();
                    (pin_h, img, s.pin_id, s.editor.items().len(), s.logger.clone())
                };
                let (pin_h, img_res, pid, ann_count, logger) = export;
                if let Ok(img) = img_res {
                    match pin_h.copy_image_to_clipboard(&img) {
                        Ok(()) => logger.log(
                            LogLevel::Info,
                            LogDomain::Pin,
                            &format!(
                                "pin_copied_via_toolbar id={pid} size={}x{} annotations={ann_count}",
                                img.width, img.height
                            ),
                        ),
                        Err(e) => logger.log(
                            LogLevel::Error,
                            LogDomain::Pin,
                            &format!("pin_copy_failed id={pid} err={e}"),
                        ),
                    }
                }
                pin_h.repaint();
                ToolbarResponse::Repaint
            }
            ToolbarAction::SavePng => {
                let export = {
                    let mut s = rc.borrow_mut();
                    let Some(pin_h) = s.pin_handle else {
                        return ToolbarResponse::None;
                    };
                    let img = s.build_export_image();
                    (pin_h, img, s.pin_id, s.logger.clone())
                };
                let (pin_h, img_res, pid, logger) = export;
                if let Ok(img) = img_res {
                    let stamp = SystemClock::new().local_datetime().format_file_stamp();
                    let default_name = format!("Ergonkit_Pin_{stamp}.png");
                    match pin_h.prompt_save_png(&default_name, &img) {
                        Ok(Some(path)) => logger.log(
                            LogLevel::Info,
                            LogDomain::Pin,
                            &format!("pin_saved_via_toolbar id={pid} path={}", path.display()),
                        ),
                        Ok(None) => {}
                        Err(e) => logger.log(
                            LogLevel::Error,
                            LogDomain::Pin,
                            &format!("pin_save_failed id={pid} err={e}"),
                        ),
                    }
                }
                pin_h.repaint();
                ToolbarResponse::Repaint
            }
            ToolbarAction::Finish | ToolbarAction::Cancel | ToolbarAction::PinSelection => {
                let (pin_h, pid, logger) = {
                    let mut s = rc.borrow_mut();
                    s.editor.commit_text_draft(1.0);
                    s.editor.set_active_tool(None);
                    s.toolbar_handle = None;
                    s.toolbar_layout = None;
                    (s.pin_handle, s.pin_id, s.logger.clone())
                };
                if let Some(h) = pin_h {
                    h.repaint();
                }
                logger.log(
                    LogLevel::Info,
                    LogDomain::Pin,
                    &format!("pin_toolbar_closed id={pid}"),
                );
                ToolbarResponse::CloseToolbar
            }
        }
    }

    fn on_closed(&mut self) {
        if let Some(rc) = self.state.upgrade() {
            let pin_h = {
                let mut s = rc.borrow_mut();
                s.toolbar_handle = None;
                s.toolbar_layout = None;
                s.editor.set_active_tool(None);
                s.pin_handle
            };
            if let Some(h) = pin_h {
                h.repaint();
            }
        }
    }
}
