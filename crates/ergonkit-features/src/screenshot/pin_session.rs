//! 桌面贴图交互会话、左上角锚点丝滑缩放动画与共享浮动图像处理工具栏编排（PinSession）
//!
//! @description 管理单张桌面贴图的拖拽、左上角固定锚点对数缓动缩放、纯百分比缩放 HUD、轮廓边框开关、
//!              动态透明度、非破坏性 7 类标注编辑、关闭暂存/彻底销毁分流与独立透明浮动工具栏
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use ergonkit_core::common::{
    Clock, DipPoint, ErgonError, ErgonResult, LocaleCatalog, LogDomain, LogLevel, MonitorInfo,
    PhysicalPoint, PhysicalRect, PhysicalSize, TextKey,
};
use ergonkit_core::screenshot::{
    clamp_pin_move_to_monitors, compute_pin_canvas_insets, compute_pin_viewport,
    format_gallery_hud_label, AnnotationEditor, AnnotationTool, BgraImage, CompactBgraImage,
    PinGroupItem, PinShadowInsets, PinTransformState, PinZoomOutcome, ToolbarAction, ToolbarLayout,
    ToolbarMode, ZoomHudState, DEFAULT_GROUP_ID,
};
use ergonkit_platform::diagnostics::AsyncLogger;
use ergonkit_platform::graphics::{compose_annotated_image, read_png_file, Canvas2D};
use ergonkit_platform::win32::{
    create_floating_toolbar_window, create_pin_window, enumerate_monitors, FloatingToolbarDelegate,
    FloatingToolbarHandle, KeyModifiers, OverlayCursor, PinMenuCommand, PinMenuState,
    PinRenderContext, PinResponse, PinWindowDelegate, PinWindowHandle, SystemClock,
    ToolbarResponse,
};
use ergonkit_ui::widgets::paint_annotation_toolbar;

use super::pin_manager::{ClosedPinSnapshot, PinWindowManager};
use super::{vk_to_move_direction, KeyMoveDriver, VK_LEFT, VK_RIGHT};

const VK_BACK: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_PRIOR: u32 = 0x21; // PageUp
const VK_NEXT: u32 = 0x22; // PageDown
const VK_C: u32 = 0x43;
const VK_S: u32 = 0x53;
const VK_Y: u32 = 0x59;
const VK_Z: u32 = 0x5A;
const VK_OEM_4: u32 = 0xDB; // '['
const VK_OEM_6: u32 = 0xDD; // ']'

/// 贴图底图存储后端：默认组走内存 QOI，持久化分组走零常驻内存的磁盘 PNG
pub(crate) enum PinImageBacking {
    /// 默认分组纯内存无损压缩态（关闭可暂存恢复，退出清空）
    MemoryQoi(CompactBgraImage),
    /// 持久化分组磁盘 PNG 态（上传 GPU 后 CPU 像素 0 B 常驻，导出/打码/重建按需读盘）
    DiskPng {
        path: PathBuf,
        width: u32,
        height: u32,
        file_bytes: u64,
    },
}

impl PinImageBacking {
    fn size(&self) -> (u32, u32) {
        match self {
            Self::MemoryQoi(c) => (c.width, c.height),
            Self::DiskPng { width, height, .. } => (*width, *height),
        }
    }

    fn is_disk_backed(&self) -> bool {
        matches!(self, Self::DiskPng { .. })
    }

    fn cpu_memory_bytes(&self) -> usize {
        match self {
            Self::MemoryQoi(c) => c.compressed_bytes(),
            Self::DiskPng { .. } => 0,
        }
    }

    fn decode(&self, mgr: &Weak<RefCell<PinWindowManager>>) -> ErgonResult<BgraImage> {
        match self {
            Self::MemoryQoi(c) => c.decode(),
            Self::DiskPng { path, .. } => {
                if let Some(m) = mgr.upgrade() {
                    let store = m.borrow().group_store();
                    let mut st = store.borrow_mut();
                    st.read_disk_image(path)
                } else {
                    read_png_file(path)
                }
            }
        }
    }
}

/// 贴图与持久化分组的绑定元信息（Plan B 画册单窗或独立钉出副本）
#[derive(Debug, Clone)]
pub(crate) struct PinGroupBinding {
    pub group_id: String,
    pub item_id: u64,
    pub is_gallery: bool,
    pub index: usize,
    pub total: usize,
}

/// 暴露给 `PinWindowManager` 的弱引用控制柄，用于 Plan B 单窗画册 O(1) 原地换图与跨组迁移
#[derive(Clone)]
pub(crate) struct PinGalleryHandle {
    state: Weak<RefCell<PinSessionState>>,
}

impl PinGalleryHandle {
    /// Plan B 核心：原地复用现有 HWND 与 GPU 后端替换底图，零新建窗、严格 O(1) 内存
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn replace_image_in_place(
        &self,
        group_id: &str,
        group_name: &str,
        item: &PinGroupItem,
        path: PathBuf,
        mut image: BgraImage,
        index: usize,
        total: usize,
        prefer_origin: Option<PhysicalPoint>,
    ) -> ErgonResult<()> {
        let rc = self
            .state
            .upgrade()
            .ok_or_else(|| ErgonError::Graphics(String::from("画册窗口已关闭")))?;

        image.origin = PhysicalPoint::new(0, 0);
        let monitors = enumerate_monitors();

        let (pin_h, old_tb, new_vp, new_insets, hold_ms) = {
            let mut s = rc.borrow_mut();
            let Some(h) = s.pin_handle else {
                return Err(ErgonError::Graphics(String::from("画册窗口句柄尚未就绪")));
            };
            let old_tb = s.toolbar_handle.take();
            s.toolbar_layout = None;
            s.editor = AnnotationEditor::new();
            s.cached_mosaic = None;
            s.release_unpacked_raw();
            s.key_move.reset();
            s.dragging_window = None;

            let keep_border = s.transform.show_border;
            let keep_opacity = s.transform.opacity_percent;
            let target_origin = prefer_origin.unwrap_or_else(|| {
                clamp_origin_into_monitors(
                    s.transform.origin,
                    PhysicalSize::new(image.width, image.height),
                    &monitors,
                )
            });

            let mut next_tf =
                PinTransformState::new(target_origin, PhysicalSize::new(image.width, image.height));
            next_tf.show_border = keep_border;
            next_tf.opacity_percent = keep_opacity;

            let new_vp = next_tf.viewport_bounds(&monitors);
            let new_insets = compute_pin_canvas_insets(next_tf.bounds(), new_vp);

            s.base_width = image.width;
            s.base_height = image.height;
            s.backing = PinImageBacking::DiskPng {
                path,
                width: image.width,
                height: image.height,
                file_bytes: item.file_bytes,
            };
            s.group_binding = Some(PinGroupBinding {
                group_id: group_id.to_string(),
                item_id: item.id,
                is_gallery: true,
                index,
                total,
            });
            s.transform = next_tf;
            s.monitors = monitors;
            s.viewport = new_vp;
            s.shadow_insets = new_insets;
            s.hud_override = format_gallery_hud_label(group_name, index, total, new_vp.width() as f32);
            let now = s.now_ms();
            let hold_ms = s.zoom_hud.trigger(now);
            (h, old_tb, new_vp, new_insets, hold_ms)
        };

        if let Some(tb) = old_tb {
            tb.close();
        }
        pin_h.set_key_move_timer(None);
        pin_h.replace_image_and_geometry_atomic(&image, new_vp, new_insets)?;
        pin_h.set_hud_timer(Some(hold_ms));
        pin_h.focus();
        // image 在此离开作用域立即 Drop，CPU 像素内存回落 0 B
        Ok(())
    }

    pub(crate) fn snapshot_for_detach(&self) -> Option<(PathBuf, u32, u32, u64, PhysicalPoint, String, u64)> {
        let rc = self.state.upgrade()?;
        let s = rc.borrow();
        let binding = s.group_binding.as_ref()?;
        match &s.backing {
            PinImageBacking::DiskPng {
                path,
                width,
                height,
                file_bytes,
            } => Some((
                path.clone(),
                *width,
                *height,
                *file_bytes,
                PhysicalPoint::new(s.transform.origin.x + 28, s.transform.origin.y + 28),
                binding.group_id.clone(),
                binding.item_id,
            )),
            PinImageBacking::MemoryQoi(_) => None,
        }
    }

    pub(crate) fn binding(&self) -> Option<PinGroupBinding> {
        let rc = self.state.upgrade()?;
        let binding = rc.borrow().group_binding.clone();
        binding
    }

    pub(crate) fn export_compact_and_origin(&self) -> Option<(CompactBgraImage, PhysicalPoint)> {
        let rc = self.state.upgrade()?;
        let s = rc.borrow();
        let origin = s.transform.origin;
        match &s.backing {
            PinImageBacking::MemoryQoi(c) if !c.is_empty() => Some((c.clone(), origin)),
            PinImageBacking::DiskPng { .. } => {
                let raw = s.backing.decode(&s.mgr).ok()?;
                Some((CompactBgraImage::encode(&raw), origin))
            }
            _ => None,
        }
    }

    /// 将当前贴图切换为磁盘持久化后端（例如默认组贴图“转正”入组后立即释放内存 QOI）
    pub(crate) fn bind_to_disk_group(
        &self,
        binding: PinGroupBinding,
        group_name: &str,
        path: PathBuf,
        file_bytes: u64,
    ) {
        let Some(rc) = self.state.upgrade() else {
            return;
        };
        let (pin_h, hold_ms) = {
            let mut s = rc.borrow_mut();
            let (w, h) = (s.base_width, s.base_height);
            s.backing = PinImageBacking::DiskPng {
                path,
                width: w,
                height: h,
                file_bytes,
            };
            s.hud_override = format_gallery_hud_label(
                group_name,
                binding.index,
                binding.total,
                s.viewport.width() as f32,
            );
            s.group_binding = Some(binding);
            let now = s.now_ms();
            let hold = s.zoom_hud.trigger(now);
            (s.pin_handle, hold)
        };
        if let Some(h) = pin_h {
            h.set_hud_timer(Some(hold_ms));
            h.repaint();
        }
    }

    /// 将持久化贴图移回默认组（转为纯内存 QOI，释放磁盘绑定）
    pub(crate) fn bind_to_default_memory(&self, compact: CompactBgraImage) {
        let Some(rc) = self.state.upgrade() else {
            return;
        };
        let pin_h = {
            let mut s = rc.borrow_mut();
            s.backing = PinImageBacking::MemoryQoi(compact);
            s.group_binding = None;
            s.hud_override = None;
            s.pin_handle
        };
        if let Some(h) = pin_h {
            h.repaint();
        }
    }
}

/// 将画册切换后的新图锚点安全钳位进当前所在显示器工作区，防止从小图切大图时窗口偏出屏幕
fn clamp_origin_into_monitors(
    origin: PhysicalPoint,
    size: PhysicalSize,
    monitors: &[MonitorInfo],
) -> PhysicalPoint {
    let mon = monitors
        .iter()
        .find(|m| m.bounds.contains(origin))
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first());
    let Some(m) = mon else {
        return origin;
    };
    let wa = m.work_area;
    let max_x = (wa.right - (size.width as i32).min(wa.width())).max(wa.left);
    let max_y = (wa.bottom - (size.height as i32).min(wa.height())).max(wa.top);
    PhysicalPoint::new(origin.x.clamp(wa.left, max_x), origin.y.clamp(wa.top, max_y))
}

struct PinSessionState {
    pin_id: u64,
    base_width: u32,
    base_height: u32,
    /// 底图存储后端（默认组保留 QOI 压缩流；持久化分组保留 DiskPng 路径，CPU 像素 0 B 常驻）
    backing: PinImageBacking,
    /// 仅在首次 GPU 上传前及工具栏马赛克编辑期间按需驻留的原始像素缓存，用毕立即释放
    unpacked_raw: Option<BgraImage>,
    /// 所属分组与 Plan B 画册位置信息（None 表示内置默认分组）
    group_binding: Option<PinGroupBinding>,
    /// 左上角 HUD 临时文本覆盖（None 表示显示缩放百分比 `{pct}%`，Some 表示画册进度角标）
    hud_override: Option<String>,
    transform: PinTransformState,
    /// 最近一次采样的在线显示器拓扑（拖拽起手与缩放时刷新，避免每帧 WM_MOUSEMOVE 系统调用）
    monitors: Vec<MonitorInfo>,
    /// 与多屏交集裁剪后的当前可视视口窗口矩形（图片真实显示区域，严格封顶屏幕面积）
    viewport: PhysicalRect,
    /// 当前 DirectComposition 固定外围画布留白边距（方案 A：仅随外露边变化，与轮廓开关解耦根治切换闪动）
    shadow_insets: PinShadowInsets,
    zoom_hud: ZoomHudState,
    key_move: KeyMoveDriver,
    clock: SystemClock,
    boot_qpc: i64,
    editor: AnnotationEditor,
    cached_mosaic: Option<(u64, BgraImage)>,
    dragging_window: Option<(PhysicalPoint, PhysicalPoint)>,
    pin_handle: Option<PinWindowHandle>,
    toolbar_handle: Option<FloatingToolbarHandle>,
    toolbar_layout: Option<ToolbarLayout>,
    stash_on_destroy: bool,
    mgr: Weak<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
    locale: Rc<RefCell<LocaleCatalog>>,
}

impl PinSessionState {
    fn from_raw_image(
        pin_id: u64,
        mut image: BgraImage,
        transform: PinTransformState,
        editor: AnnotationEditor,
        mgr: Weak<RefCell<PinWindowManager>>,
        logger: AsyncLogger,
        locale: Rc<RefCell<LocaleCatalog>>,
    ) -> Self {
        image.origin = PhysicalPoint::new(0, 0);
        let compact_image = CompactBgraImage::encode(&image);
        Self::from_parts(
            pin_id,
            PinImageBacking::MemoryQoi(compact_image),
            Some(image),
            None,
            None,
            transform,
            editor,
            mgr,
            logger,
            locale,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        pin_id: u64,
        backing: PinImageBacking,
        unpacked_raw: Option<BgraImage>,
        group_binding: Option<PinGroupBinding>,
        initial_hud: Option<String>,
        transform: PinTransformState,
        editor: AnnotationEditor,
        mgr: Weak<RefCell<PinWindowManager>>,
        logger: AsyncLogger,
        locale: Rc<RefCell<LocaleCatalog>>,
    ) -> Self {
        let (base_width, base_height) = backing.size();
        let monitors = enumerate_monitors();
        let viewport = transform.viewport_bounds(&monitors);
        let shadow_insets = compute_pin_canvas_insets(transform.bounds(), viewport);
        let clock = SystemClock::new();
        let boot_qpc = clock.qpc_now();
        let mut zoom_hud = ZoomHudState::new();
        if initial_hud.is_some() {
            let _ = zoom_hud.trigger(0);
        }
        Self {
            pin_id,
            base_width,
            base_height,
            backing,
            unpacked_raw,
            group_binding,
            hud_override: initial_hud,
            transform,
            monitors,
            viewport,
            shadow_insets,
            zoom_hud,
            key_move: KeyMoveDriver::new(),
            clock,
            boot_qpc,
            editor,
            cached_mosaic: None,
            dragging_window: None,
            pin_handle: None,
            toolbar_handle: None,
            toolbar_layout: None,
            stash_on_destroy: false,
            mgr,
            logger,
            locale,
        }
    }

    /// 立即释放已解压的原始像素缓冲，让活跃贴图回落至低内存 QOI 压缩态
    fn release_unpacked_raw(&mut self) {
        if let Some(mut raw) = self.unpacked_raw.take() {
            raw.pixels.clear();
            raw.pixels.shrink_to_fit();
        }
    }

    fn now_us(&self) -> u64 {
        self.clock.elapsed_us(self.boot_qpc, self.clock.qpc_now())
    }

    fn now_ms(&self) -> u64 {
        self.now_us() / 1000
    }

    /// 将视口客户区物理坐标精确换算回 1:1 原始底图像素坐标（完整兼容 500% 放大与离屏裁切）
    fn client_to_image(&self, client_pt: PhysicalPoint) -> PhysicalPoint {
        let logical = self.transform.bounds();
        let logical_x = client_pt.x + (self.viewport.left - logical.left);
        let logical_y = client_pt.y + (self.viewport.top - logical.top);
        let ix = ((logical_x as f64) * f64::from(self.base_width)
            / f64::from(logical.width().max(1)))
        .round() as i32;
        let iy = ((logical_y as f64) * f64::from(self.base_height)
            / f64::from(logical.height().max(1)))
        .round() as i32;
        PhysicalPoint::new(
            ix.clamp(0, self.base_width as i32),
            iy.clamp(0, self.base_height as i32),
        )
    }

    /// 返回 `(最新工具栏虚拟包围盒, 内部主/子栏相对布局是否发生变化需要重绘)`
    fn recompute_toolbar_layout(&mut self) -> Option<(PhysicalRect, bool)> {
        let prev_shape = self.toolbar_layout.as_ref().map(|l| {
            (
                l.main_bar_local,
                l.sub_bar_local,
                l.tooltip_band_local,
                l.scale,
            )
        });
        let layout = ToolbarLayout::compute(
            ToolbarMode::PinEdit,
            self.viewport,
            &self.monitors,
            self.editor.active_tool(),
            self.editor.color_index(),
            self.editor.thickness(),
            self.editor.can_undo(),
            self.editor.can_redo(),
        );
        let next_shape = (
            layout.main_bar_local,
            layout.sub_bar_local,
            layout.tooltip_band_local,
            layout.scale,
        );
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
        // 工具栏编辑马赛克期间按需解码并短暂缓存原始像素，退出编辑工具栏时立刻释放
        if self.toolbar_handle.is_some() {
            if self.unpacked_raw.is_none() {
                self.unpacked_raw = self.backing.decode(&self.mgr).ok();
            }
            if let Some(raw) = self.unpacked_raw.as_ref() {
                self.cached_mosaic = self
                    .editor
                    .build_mosaic_image(raw, raw.bounds(), 1.0)
                    .map(|img| (rev, img));
            }
        } else if let Ok(raw) = self.backing.decode(&self.mgr) {
            self.cached_mosaic = self
                .editor
                .build_mosaic_image(&raw, raw.bounds(), 1.0)
                .map(|img| (rev, img));
        }
    }

    fn build_export_image(&mut self) -> ErgonResult<BgraImage> {
        self.editor.commit_text_draft(1.0);
        if let Some(raw) = self.unpacked_raw.as_ref() {
            compose_annotated_image(raw, self.editor.items())
        } else {
            let raw = self.backing.decode(&self.mgr)?;
            compose_annotated_image(&raw, self.editor.items())
        }
    }

    fn resolve_cursor(&self) -> OverlayCursor {
        if self.toolbar_handle.is_some() {
            match self.editor.active_tool() {
                None => OverlayCursor::Arrow,
                Some(AnnotationTool::Text) => OverlayCursor::IBeam,
                Some(_) => OverlayCursor::Cross,
            }
        } else {
            OverlayCursor::Arrow
        }
    }

    fn build_menu_state(&self) -> PinMenuState {
        let cur_sz = self.transform.current_size();
        let current_group_id = self
            .group_binding
            .as_ref()
            .map_or(DEFAULT_GROUP_ID, |b| b.group_id.as_str());

        let (group_name, available_groups) = if let Some(mgr) = self.mgr.upgrade() {
            let store = mgr.borrow().group_store();
            let st = store.borrow();
            let gname = st
                .registry()
                .group_by_id(current_group_id)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| self.locale.borrow().get(TextKey::GroupDefaultName).to_string());
            let list: Vec<(String, bool)> = st
                .registry()
                .groups()
                .iter()
                .map(|g| (g.name.clone(), g.id == current_group_id))
                .collect();
            (gname, list)
        } else {
            (
                self.locale.borrow().get(TextKey::GroupDefaultName).to_string(),
                Vec::new(),
            )
        };

        let gallery_position = self
            .group_binding
            .as_ref()
            .filter(|b| b.is_gallery && b.total > 0)
            .map(|b| (b.index + 1, b.total));

        PinMenuState {
            toolbar_visible: self.toolbar_handle.is_some(),
            show_border: self.transform.show_border,
            scale_percent: self.transform.scale_percent(),
            opacity_percent: self.transform.opacity_percent,
            base_width: self.base_width,
            base_height: self.base_height,
            current_width: cur_sz.width,
            current_height: cur_sz.height,
            origin: self.transform.origin,
            annotation_count: self.editor.items().len(),
            base_memory_bytes: self.backing.cpu_memory_bytes(),
            is_disk_backed: self.backing.is_disk_backed(),
            group_name,
            is_default_group: current_group_id == DEFAULT_GROUP_ID,
            gallery_position,
            available_groups,
        }
    }
}

/// 创建一张全新贴图窗口会话（默认分组：上传 GPU 后转为 QOI 紧凑压缩态并释放原始大内存）
pub(crate) fn spawn_pin_session_window(
    pin_id: u64,
    image: BgraImage,
    origin: PhysicalPoint,
    mgr: Weak<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
    locale: Rc<RefCell<LocaleCatalog>>,
) -> ErgonResult<(PinWindowHandle, PinGalleryHandle)> {
    let transform = PinTransformState::new(origin, PhysicalSize::new(image.width, image.height));
    let state = Rc::new(RefCell::new(PinSessionState::from_raw_image(
        pin_id,
        image,
        transform,
        AnnotationEditor::new(),
        mgr,
        logger,
        Rc::clone(&locale),
    )));
    let gallery_handle = PinGalleryHandle {
        state: Rc::downgrade(&state),
    };
    let controller = Box::new(PinWindowController { state });
    let handle = create_pin_window(pin_id, locale, controller)?;
    Ok((handle, gallery_handle))
}

/// 创建磁盘持久化贴图会话（Plan B 单窗画册或独立钉出副本：跳过 QOI 编码，上传 GPU 后 CPU 像素 0 B 常驻）
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_disk_pin_session_window(
    pin_id: u64,
    mut image: BgraImage,
    origin: PhysicalPoint,
    path: PathBuf,
    file_bytes: u64,
    binding: PinGroupBinding,
    group_name: &str,
    mgr: Weak<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
    locale: Rc<RefCell<LocaleCatalog>>,
) -> ErgonResult<(PinWindowHandle, PinGalleryHandle)> {
    image.origin = PhysicalPoint::new(0, 0);
    let w = image.width;
    let h = image.height;
    let transform = PinTransformState::new(origin, PhysicalSize::new(w, h));
    let monitors = enumerate_monitors();
    let vp = transform.viewport_bounds(&monitors);
    let initial_hud = if binding.is_gallery {
        format_gallery_hud_label(group_name, binding.index, binding.total, vp.width() as f32)
    } else {
        None
    };
    let backing = PinImageBacking::DiskPng {
        path,
        width: w,
        height: h,
        file_bytes,
    };
    let state = Rc::new(RefCell::new(PinSessionState::from_parts(
        pin_id,
        backing,
        Some(image),
        Some(binding),
        initial_hud,
        transform,
        AnnotationEditor::new(),
        mgr,
        logger,
        Rc::clone(&locale),
    )));
    let gallery_handle = PinGalleryHandle {
        state: Rc::downgrade(&state),
    };
    let controller = Box::new(PinWindowController { state });
    let handle = create_pin_window(pin_id, locale, controller)?;
    Ok((handle, gallery_handle))
}

/// 从已关闭暂存快照恢复贴图窗口会话（直接复用 QOI 压缩流零重复编码，完整还原位置、倍率、透明度、轮廓与历史标注）
pub(crate) fn spawn_pin_session_window_with_state(
    pin_id: u64,
    compact_image: CompactBgraImage,
    transform: PinTransformState,
    editor: AnnotationEditor,
    mgr: Weak<RefCell<PinWindowManager>>,
    logger: AsyncLogger,
    locale: Rc<RefCell<LocaleCatalog>>,
) -> ErgonResult<(PinWindowHandle, PinGalleryHandle)> {
    let state = Rc::new(RefCell::new(PinSessionState::from_parts(
        pin_id,
        PinImageBacking::MemoryQoi(compact_image),
        None,
        None,
        None,
        transform,
        editor,
        mgr,
        logger,
        Rc::clone(&locale),
    )));
    let gallery_handle = PinGalleryHandle {
        state: Rc::downgrade(&state),
    };
    let controller = Box::new(PinWindowController { state });
    let handle = create_pin_window(pin_id, locale, controller)?;
    Ok((handle, gallery_handle))
}

struct PinWindowController {
    state: Rc<RefCell<PinSessionState>>,
}

impl PinWindowController {
    /// 即时应用视口裁剪缩放结果（0ms 零拖影响应、全屏放大 100%→500% 零表面重分配、固定左上角锚点与多屏防消失自动归位）
    fn apply_zoom_and_hud(
        &self,
        outcome: PinZoomOutcome,
        monitors: Vec<MonitorInfo>,
    ) -> PinResponse {
        let (pin_opt, old_vp, old_insets, new_vp, new_insets, hold_ms) = {
            let mut s = self.state.borrow_mut();
            s.monitors = monitors;
            let old_vp = s.viewport;
            let old_insets = s.shadow_insets;
            let new_vp = s.transform.viewport_bounds(&s.monitors);
            let new_insets = compute_pin_canvas_insets(s.transform.bounds(), new_vp);
            s.viewport = new_vp;
            s.shadow_insets = new_insets;
            s.hud_override = None;
            let now = s.now_ms();
            let hold_ms = s.zoom_hud.trigger(now);
            (s.pin_handle, old_vp, old_insets, new_vp, new_insets, hold_ms)
        };

        if let Some(pin_h) = pin_opt {
            pin_h.set_hud_timer(Some(hold_ms));
            if outcome.origin_reset || outcome.scale_changed {
                let old_hwnd = old_insets.expand_rect(old_vp);
                let new_hwnd = new_insets.expand_rect(new_vp);
                let hwnd_changed = old_hwnd != new_hwnd || old_insets != new_insets;

                if !hwnd_changed {
                    // 视口与外围阴影均已被屏幕封顶（如全屏图 100%→500%）：零 SetWindowPos、零 SwapChain 重建！
                    pin_h.repaint_now();
                } else {
                    pin_h.set_viewport_and_shadow_atomic(new_vp, new_insets);
                    self.sync_toolbar_after_geometry_change();
                }
                return PinResponse::None;
            }
            // 已到 10% / 500% 边界时仍亮起纯百分比 HUD 反馈极限状态
            return PinResponse::Repaint;
        }
        PinResponse::None
    }

    fn zoom_by_wheel(&self, wheel_steps: i32) -> PinResponse {
        let monitors = enumerate_monitors();
        let outcome = self
            .state
            .borrow_mut()
            .transform
            .step_zoom_top_left(wheel_steps, &monitors);
        self.apply_zoom_and_hud(outcome, monitors)
    }

    fn zoom_to_percent(&self, pct: u32) -> PinResponse {
        let monitors = enumerate_monitors();
        let outcome = self
            .state
            .borrow_mut()
            .transform
            .set_scale_percent_top_left(pct, &monitors);
        self.apply_zoom_and_hud(outcome, monitors)
    }

    fn open_or_close_toolbar(&mut self) -> PinResponse {
        let existing_tb = {
            let mut s = self.state.borrow_mut();
            if let Some(tb) = s.toolbar_handle.take() {
                s.editor.commit_text_draft(1.0);
                s.editor.set_active_tool(None);
                s.toolbar_layout = None;
                s.release_unpacked_raw();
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

        let prep = {
            let mut s = self.state.borrow_mut();
            let Some(pin_h) = s.pin_handle else {
                return PinResponse::None;
            };
            s.monitors = enumerate_monitors();
            s.viewport = s.transform.viewport_bounds(&s.monitors);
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
            dragging_slider: false,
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

    /// 立即停止方向键长按移动并关闭定时器（失焦/开始拖拽/弹菜单/关闭窗口时调用，确保 0% 空载 CPU）
    fn stop_key_move(&self) {
        let pin_opt = {
            let mut s = self.state.borrow_mut();
            if s.key_move.is_active() {
                s.key_move.reset();
                s.pin_handle
            } else {
                None
            }
        };
        if let Some(h) = pin_opt {
            h.set_key_move_timer(None);
        }
    }

    /// 执行一次多屏边缘钳位后的方向键位移，返回 `(X轴是否撞边受阻, Y轴是否撞边受阻)`
    fn apply_keyboard_move_delta(&self, dx: i32, dy: i32) -> (bool, bool) {
        if dx == 0 && dy == 0 {
            return (false, false);
        }

        enum KeyMoveDispatch {
            NoChange,
            MoveOnly {
                handle: PinWindowHandle,
                new_vp_origin: PhysicalPoint,
                insets: PinShadowInsets,
                toolbar: Option<(FloatingToolbarHandle, PhysicalRect, bool)>,
            },
            PanViewport {
                handle: PinWindowHandle,
                toolbar: Option<(FloatingToolbarHandle, PhysicalRect, bool)>,
            },
            GeometryAtomic {
                handle: PinWindowHandle,
                new_vp: PhysicalRect,
                insets: PinShadowInsets,
                toolbar: Option<(FloatingToolbarHandle, PhysicalRect, bool)>,
            },
        }

        let (dispatch, blocked_x, blocked_y) = {
            let mut s = self.state.borrow_mut();
            let old_logical = s.transform.bounds();
            let (applied_dx, applied_dy) =
                clamp_pin_move_to_monitors(old_logical, dx, dy, &s.monitors);
            let blocked_x = dx != 0 && applied_dx != dx;
            let blocked_y = dy != 0 && applied_dy != dy;
            if applied_dx == 0 && applied_dy == 0 {
                (KeyMoveDispatch::NoChange, blocked_x, blocked_y)
            } else {
                let old_vp = s.viewport;
                let old_insets = s.shadow_insets;
                s.transform.origin = PhysicalPoint::new(
                    s.transform.origin.x.saturating_add(applied_dx),
                    s.transform.origin.y.saturating_add(applied_dy),
                );
                let new_logical = s.transform.bounds();
                let new_vp = compute_pin_viewport(new_logical, &s.monitors);
                let new_insets = compute_pin_canvas_insets(new_logical, new_vp);
                s.viewport = new_vp;
                s.shadow_insets = new_insets;

                let old_offset = (old_vp.left - old_logical.left, old_vp.top - old_logical.top);
                let new_offset = (new_vp.left - new_logical.left, new_vp.top - new_logical.top);
                let old_hwnd = old_insets.expand_rect(old_vp);
                let new_hwnd = new_insets.expand_rect(new_vp);
                let hwnd_pos_changed =
                    new_hwnd.left != old_hwnd.left || new_hwnd.top != old_hwnd.top;
                let hwnd_size_changed =
                    new_hwnd.width() != old_hwnd.width() || new_hwnd.height() != old_hwnd.height();
                let content_offset_changed = new_offset != old_offset || new_insets != old_insets;

                let toolbar = if let Some(tb) = s.toolbar_handle {
                    s.recompute_toolbar_layout().map(|(b, ch)| (tb, b, ch))
                } else {
                    None
                };

                let d = if let Some(handle) = s.pin_handle {
                    if !hwnd_size_changed && !content_offset_changed {
                        KeyMoveDispatch::MoveOnly {
                            handle,
                            new_vp_origin: PhysicalPoint::new(new_vp.left, new_vp.top),
                            insets: new_insets,
                            toolbar,
                        }
                    } else if !hwnd_pos_changed && !hwnd_size_changed {
                        KeyMoveDispatch::PanViewport { handle, toolbar }
                    } else {
                        KeyMoveDispatch::GeometryAtomic {
                            handle,
                            new_vp,
                            insets: new_insets,
                            toolbar,
                        }
                    }
                } else {
                    KeyMoveDispatch::NoChange
                };
                (d, blocked_x, blocked_y)
            }
        };

        match dispatch {
            KeyMoveDispatch::NoChange => {}
            KeyMoveDispatch::MoveOnly {
                handle,
                new_vp_origin,
                insets,
                toolbar,
            } => {
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    if let Some(tb_hwnd) = tb.prepare_same_size_move(bounds) {
                        handle.set_position_batched(
                            new_vp_origin,
                            insets,
                            Some((tb_hwnd, PhysicalPoint::new(bounds.left, bounds.top))),
                        );
                    } else {
                        handle.set_position_batched(new_vp_origin, insets, None);
                        tb.set_bounds(bounds);
                    }
                    if shape_changed {
                        tb.request_repaint();
                    }
                } else {
                    handle.set_position_batched(new_vp_origin, insets, None);
                }
            }
            KeyMoveDispatch::PanViewport { handle, toolbar } => {
                handle.repaint();
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    tb.set_bounds(bounds);
                    if shape_changed {
                        tb.request_repaint();
                    }
                }
            }
            KeyMoveDispatch::GeometryAtomic {
                handle,
                new_vp,
                insets,
                toolbar,
            } => {
                handle.set_viewport_and_shadow_atomic(new_vp, insets);
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    tb.set_bounds(bounds);
                    if shape_changed {
                        tb.request_repaint();
                    }
                }
            }
        }

        (blocked_x, blocked_y)
    }

    fn close_to_stash(&mut self) -> PinResponse {
        self.stop_key_move();
        let (pin_h, tb) = {
            let mut s = self.state.borrow_mut();
            s.editor.commit_text_draft(1.0);
            s.editor.set_active_tool(None);
            s.zoom_hud.hide();
            s.stash_on_destroy = true;
            s.toolbar_layout = None;
            (s.pin_handle, s.toolbar_handle.take())
        };
        if let Some(h) = pin_h {
            h.set_hud_timer(None);
        }
        if let Some(tb_h) = tb {
            tb_h.close();
        }
        PinResponse::CloseWindow
    }

    fn destroy_permanently(&mut self) -> PinResponse {
        self.stop_key_move();
        let (pin_h, tb) = {
            let mut s = self.state.borrow_mut();
            s.zoom_hud.hide();
            s.stash_on_destroy = false;
            s.toolbar_layout = None;
            (s.pin_handle, s.toolbar_handle.take())
        };
        if let Some(h) = pin_h {
            h.set_hud_timer(None);
        }
        if let Some(tb_h) = tb {
            tb_h.close();
        }
        PinResponse::CloseWindow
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
        if let Some(raw) = s.unpacked_raw.as_ref() {
            f(raw);
        } else if let Ok(decoded) = s.backing.decode(&s.mgr) {
            f(&decoded);
        }
    }

    fn initial_geometry(&self) -> (PhysicalRect, PinShadowInsets, u8, bool) {
        let s = self.state.borrow();
        (
            s.viewport,
            s.shadow_insets,
            s.transform.opacity_percent,
            s.transform.show_border,
        )
    }

    fn on_attached(&mut self, handle: PinWindowHandle) {
        let start_hud_ms = {
            let mut s = self.state.borrow_mut();
            s.pin_handle = Some(handle);
            // GPU 位图已上传完毕，立即释放 8-15 MB 原始 CPU 像素缓冲（DiskPng 态归回 0 B 像素常驻）
            s.release_unpacked_raw();
            if s.hud_override.is_some() {
                let now = s.now_ms();
                Some(s.zoom_hud.trigger(now))
            } else {
                None
            }
        };
        if let Some(hold_ms) = start_hud_ms {
            handle.set_hud_timer(Some(hold_ms));
        }
    }

    fn on_paint(&mut self, ctx: &mut PinRenderContext<'_>) {
        let mut s = self.state.borrow_mut();
        s.refresh_mosaic_cache();
        let draft = s.editor.current_draft_item(1.0);
        let logical_rect = s.transform.bounds();
        let viewport_rect = s.viewport;
        let show_border = s.transform.show_border;
        let toolbar_visible = s.toolbar_handle.is_some();
        let hud_alpha = s.zoom_hud.alpha();
        let pct_label;
        let hud_pill = if hud_alpha > 0.01 {
            if let Some(custom) = s.hud_override.as_deref() {
                Some((custom, hud_alpha))
            } else {
                pct_label = format!("{}%", s.transform.scale_percent());
                Some((pct_label.as_str(), hud_alpha))
            }
        } else {
            None
        };
        let mosaic_opt = s.cached_mosaic.as_ref().map(|(rev, img)| (*rev, img));
        ctx.draw_frame(
            logical_rect,
            viewport_rect,
            show_border,
            toolbar_visible,
            hud_pill,
            mosaic_opt,
            s.editor.items(),
            draft.as_ref(),
        );
    }

    fn on_timer(&mut self) -> PinResponse {
        let (pin_h, next_timer_ms, need_repaint) = {
            let mut s = self.state.borrow_mut();
            let prev_alpha = s.zoom_hud.alpha();
            let now = s.now_ms();
            let tick = s.zoom_hud.tick(now);
            let alpha_changed = (tick.alpha - prev_alpha).abs() > 0.005
                || (tick.next_timer_ms.is_none() && prev_alpha > 0.0);
            (s.pin_handle, tick.next_timer_ms, alpha_changed)
        };

        if let Some(h) = pin_h {
            h.set_hud_timer(next_timer_ms);
        }

        if need_repaint {
            PinResponse::Repaint
        } else {
            PinResponse::None
        }
    }

    fn on_key_move_timer(&mut self, live_arrow_mask: u8) -> PinResponse {
        let (dx, dy, next_timer, pin_opt) = {
            let mut s = self.state.borrow_mut();
            let now_us = s.now_us();
            if s.editor.is_text_editing() || s.dragging_window.is_some() {
                s.key_move.reset();
                (0, 0, None, s.pin_handle)
            } else {
                let ((dx, dy), next_timer) = s.key_move.on_timer(live_arrow_mask, now_us);
                (dx, dy, next_timer, s.pin_handle)
            }
        };

        if dx != 0 || dy != 0 {
            let (blocked_x, blocked_y) = self.apply_keyboard_move_delta(dx, dy);
            if blocked_x || blocked_y {
                self.state
                    .borrow_mut()
                    .key_move
                    .clear_blocked_axis(blocked_x, blocked_y);
            }
        }

        if let Some(h) = pin_opt {
            h.set_key_move_timer(next_timer);
        }
        PinResponse::None
    }

    fn on_mouse_move(
        &mut self,
        client_pt: PhysicalPoint,
        screen_pt: PhysicalPoint,
    ) -> (PinResponse, OverlayCursor) {
        enum MoveAction {
            Redraw(OverlayCursor),
            DragMoveOnly {
                handle: PinWindowHandle,
                new_vp_origin: PhysicalPoint,
                insets: PinShadowInsets,
                toolbar: Option<(FloatingToolbarHandle, PhysicalRect, bool)>,
            },
            DragPanViewport {
                handle: PinWindowHandle,
                toolbar: Option<(FloatingToolbarHandle, PhysicalRect, bool)>,
            },
            DragGeometryAtomic {
                handle: PinWindowHandle,
                new_vp: PhysicalRect,
                insets: PinShadowInsets,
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
                let old_logical = s.transform.bounds();
                let old_vp = s.viewport;
                let old_insets = s.shadow_insets;
                let nx = start_origin.x + (screen_pt.x - start_cur.x);
                let ny = start_origin.y + (screen_pt.y - start_cur.y);
                s.transform.origin = PhysicalPoint::new(nx, ny);
                let new_logical = s.transform.bounds();
                let new_vp = compute_pin_viewport(new_logical, &s.monitors);
                let new_insets = compute_pin_canvas_insets(new_logical, new_vp);
                s.viewport = new_vp;
                s.shadow_insets = new_insets;

                let old_offset = (old_vp.left - old_logical.left, old_vp.top - old_logical.top);
                let new_offset = (new_vp.left - new_logical.left, new_vp.top - new_logical.top);
                let old_hwnd = old_insets.expand_rect(old_vp);
                let new_hwnd = new_insets.expand_rect(new_vp);
                let hwnd_pos_changed =
                    new_hwnd.left != old_hwnd.left || new_hwnd.top != old_hwnd.top;
                let hwnd_size_changed =
                    new_hwnd.width() != old_hwnd.width() || new_hwnd.height() != old_hwnd.height();
                let content_offset_changed = new_offset != old_offset || new_insets != old_insets;

                let toolbar = if let Some(tb) = s.toolbar_handle {
                    s.recompute_toolbar_layout().map(|(b, ch)| (tb, b, ch))
                } else {
                    None
                };
                if let Some(handle) = s.pin_handle {
                    if !hwnd_size_changed && !content_offset_changed {
                        // 普通屏内小图拖拽：纯位置位移，零 GPU 重绘
                        MoveAction::DragMoveOnly {
                            handle,
                            new_vp_origin: PhysicalPoint::new(new_vp.left, new_vp.top),
                            insets: new_insets,
                            toolbar,
                        }
                    } else if !hwnd_pos_changed && !hwnd_size_changed {
                        // 超屏放大图拖入视野：视口与阴影窗口纹丝不动，仅 GPU 瞬时更新 UV 偏移（< 0.5ms）
                        MoveAction::DragPanViewport { handle, toolbar }
                    } else {
                        // 跨越屏幕边缘时单帧原子同步视口位置、阴影边距与重绘
                        MoveAction::DragGeometryAtomic {
                            handle,
                            new_vp,
                            insets: new_insets,
                            toolbar,
                        }
                    }
                } else {
                    MoveAction::Idle(OverlayCursor::Arrow)
                }
            } else {
                MoveAction::Idle(s.resolve_cursor())
            }
        };

        match action {
            MoveAction::Redraw(cur) => (PinResponse::Repaint, cur),
            MoveAction::DragMoveOnly {
                handle,
                new_vp_origin,
                insets,
                toolbar,
            } => {
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    if let Some(tb_hwnd) = tb.prepare_same_size_move(bounds) {
                        handle.set_position_batched(
                            new_vp_origin,
                            insets,
                            Some((tb_hwnd, PhysicalPoint::new(bounds.left, bounds.top))),
                        );
                    } else {
                        handle.set_position_batched(new_vp_origin, insets, None);
                        tb.set_bounds(bounds);
                    }
                    if shape_changed {
                        tb.request_repaint();
                    }
                } else {
                    handle.set_position_batched(new_vp_origin, insets, None);
                }
                (PinResponse::None, OverlayCursor::Arrow)
            }
            MoveAction::DragPanViewport { handle, toolbar } => {
                // 超屏放大图平移走 WM_PAINT 合并提交，杜绝高回报率鼠标下同步 Present(0) 阻塞双缓冲队列
                handle.repaint();
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    tb.set_bounds(bounds);
                    if shape_changed {
                        tb.request_repaint();
                    }
                }
                (PinResponse::None, OverlayCursor::Arrow)
            }
            MoveAction::DragGeometryAtomic {
                handle,
                new_vp,
                insets,
                toolbar,
            } => {
                handle.set_viewport_and_shadow_atomic(new_vp, insets);
                if let Some((tb, bounds, shape_changed)) = toolbar {
                    tb.set_bounds(bounds);
                    if shape_changed {
                        tb.request_repaint();
                    }
                }
                (PinResponse::None, OverlayCursor::Arrow)
            }
            MoveAction::Idle(cur) => (PinResponse::None, cur),
        }
    }

    fn on_left_down(&mut self, client_pt: PhysicalPoint, screen_pt: PhysicalPoint) -> PinResponse {
        self.stop_key_move();
        let mut need_tb_sync = false;
        let mut enter_drag_handle: Option<PinWindowHandle> = None;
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
                // 起手拖拽前刷新一次多屏拓扑缓存，后续高频 WM_MOUSEMOVE 零系统调用
                s.monitors = enumerate_monitors();
                s.dragging_window = Some((screen_pt, s.transform.origin));
                enter_drag_handle = s.pin_handle;
                PinResponse::None
            }
        };
        if let Some(pin_h) = enter_drag_handle {
            pin_h.set_drag_mode(true);
        }
        if need_tb_sync {
            self.sync_toolbar_after_editor_change();
        }
        resp
    }

    fn on_left_up(&mut self, _client_pt: PhysicalPoint, _screen_pt: PhysicalPoint) -> PinResponse {
        let (resp, need_tb_sync, leave_drag_handle) = {
            let mut s = self.state.borrow_mut();
            let was_dragging = s.dragging_window.take().is_some();
            let leave_h = if was_dragging { s.pin_handle } else { None };
            if s.editor.end_pointer(1.0) {
                (PinResponse::Repaint, true, leave_h)
            } else {
                (PinResponse::None, false, leave_h)
            }
        };
        if let Some(pin_h) = leave_drag_handle {
            pin_h.set_drag_mode(false);
        }
        if need_tb_sync {
            self.sync_toolbar_after_editor_change();
        }
        resp
    }

    fn on_left_double_click(&mut self, _client_pt: PhysicalPoint) -> PinResponse {
        let toolbar_open = self.state.borrow().toolbar_handle.is_some();
        if toolbar_open {
            PinResponse::None
        } else {
            // 双击贴图等同右键「关闭」：隐藏并释放渲染表面，可从托盘恢复
            self.close_to_stash()
        }
    }

    fn on_middle_up(&mut self) -> PinResponse {
        // 拖拽贴图或正在标注绘制/编辑文字期间屏蔽中键误触，其余情况一键复位 100% 缩放并弹出百分比 HUD
        let busy = {
            let s = self.state.borrow();
            s.dragging_window.is_some()
                || s.editor.is_drawing_pointer()
                || s.editor.is_text_editing()
        };
        if busy {
            return PinResponse::None;
        }
        self.zoom_to_percent(100)
    }

    fn on_right_up(&mut self) -> (PinResponse, Option<PinMenuState>) {
        self.stop_key_move();
        let (committed, menu_state) = {
            let mut s = self.state.borrow_mut();
            let committed = s.editor.commit_text_draft(1.0);
            let menu = s.build_menu_state();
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
            PinMenuCommand::CopyImage => {
                self.perform_copy();
                PinResponse::None
            }
            PinMenuCommand::SavePng => {
                self.perform_save_png();
                PinResponse::None
            }
            PinMenuCommand::ToggleToolbar => self.open_or_close_toolbar(),
            PinMenuCommand::ToggleBorder => {
                // 方案 A：固定外围画布不改 HWND 坐标与 SwapChain 尺寸，仅返回 SyncBorder 交由宿主有序提交渲染与裁剪区
                let show_border = self.state.borrow_mut().transform.toggle_border();
                PinResponse::SyncBorder { show_border }
            }
            PinMenuCommand::SetScalePercent(pct) => self.zoom_to_percent(pct),
            PinMenuCommand::ResetScale => self.zoom_to_percent(100),
            PinMenuCommand::SetOpacityPercent(pct) => {
                let upd = {
                    let mut s = self.state.borrow_mut();
                    if s.transform.set_opacity(pct) {
                        s.pin_handle.map(|h| {
                            (
                                h,
                                s.transform.opacity_percent,
                                s.transform.layered_alpha_u8(),
                            )
                        })
                    } else {
                        None
                    }
                };
                if let Some((h, op, alpha)) = upd {
                    h.set_opacity(op, alpha);
                }
                PinResponse::None
            }
            PinMenuCommand::ResetOpacity => {
                let upd = {
                    let mut s = self.state.borrow_mut();
                    if s.transform.set_opacity(100) {
                        s.pin_handle.map(|h| {
                            (
                                h,
                                s.transform.opacity_percent,
                                s.transform.layered_alpha_u8(),
                            )
                        })
                    } else {
                        None
                    }
                };
                if let Some((h, op, alpha)) = upd {
                    h.set_opacity(op, alpha);
                }
                PinResponse::None
            }
            PinMenuCommand::GalleryPrev => {
                let mgr_opt = self.state.borrow().mgr.upgrade();
                if let Some(mgr) = mgr_opt {
                    let _ = PinWindowManager::step_gallery(&mgr, -1);
                }
                PinResponse::None
            }
            PinMenuCommand::GalleryNext => {
                let mgr_opt = self.state.borrow().mgr.upgrade();
                if let Some(mgr) = mgr_opt {
                    let _ = PinWindowManager::step_gallery(&mgr, 1);
                }
                PinResponse::None
            }
            PinMenuCommand::GalleryDetach => {
                let (pid, mgr_opt) = {
                    let s = self.state.borrow();
                    (s.pin_id, s.mgr.upgrade())
                };
                if let Some(mgr) = mgr_opt {
                    let _ = PinWindowManager::detach_gallery_copy(&mgr, pid);
                }
                PinResponse::None
            }
            PinMenuCommand::MoveToGroup(idx) => {
                let (pid, mgr_opt) = {
                    let s = self.state.borrow();
                    (s.pin_id, s.mgr.upgrade())
                };
                if let Some(mgr) = mgr_opt {
                    let _ = PinWindowManager::move_pin_to_group_index(&mgr, pid, idx);
                }
                PinResponse::None
            }
            PinMenuCommand::ClosePin => self.close_to_stash(),
            PinMenuCommand::DestroyPin => {
                let (pid, is_persisted, mgr_opt) = {
                    let s = self.state.borrow();
                    (s.pin_id, s.group_binding.is_some(), s.mgr.upgrade())
                };
                if is_persisted {
                    if let Some(mgr) = mgr_opt {
                        // 从持久化分组磁盘删除当前图：若画册还有下一张图则原地切换，否则关闭窗口
                        if PinWindowManager::delete_persisted_pin_item(&mgr, pid) {
                            return PinResponse::None;
                        }
                    }
                }
                self.destroy_permanently()
            }
        }
    }

    fn on_mouse_wheel(&mut self, steps: i32, ctrl_down: bool, alt_down: bool) -> PinResponse {
        if alt_down && !ctrl_down {
            let (is_gallery, mgr_opt) = {
                let s = self.state.borrow();
                (
                    s.group_binding.as_ref().is_some_and(|b| b.is_gallery),
                    s.mgr.upgrade(),
                )
            };
            if is_gallery {
                if let Some(mgr) = mgr_opt {
                    let delta = if steps > 0 { -1 } else { 1 };
                    let _ = PinWindowManager::step_gallery(&mgr, delta);
                }
                return PinResponse::None;
            }
        }
        if ctrl_down {
            let upd = {
                let mut s = self.state.borrow_mut();
                if s.transform.adjust_opacity(steps) {
                    s.pin_handle.map(|h| {
                        (
                            h,
                            s.transform.opacity_percent,
                            s.transform.layered_alpha_u8(),
                        )
                    })
                } else {
                    None
                }
            };
            if let Some((h, op, alpha)) = upd {
                h.set_opacity(op, alpha);
            }
            PinResponse::None
        } else {
            self.zoom_by_wheel(steps)
        }
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers, is_repeat: bool) -> PinResponse {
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

        // 贴图工具栏打开且激活标注工具（大小滑块可见）时，左右方向键逐级微调滑块大小
        if !mods.ctrl && !mods.alt && !mods.win && (vk == VK_LEFT || vk == VK_RIGHT) {
            let slider_adjusted = {
                let mut s = self.state.borrow_mut();
                if s.toolbar_handle.is_some() && s.editor.active_tool().is_some() {
                    let delta = if vk == VK_LEFT { -1 } else { 1 };
                    Some(s.editor.adjust_thickness(delta))
                } else {
                    None
                }
            };
            if let Some(changed) = slider_adjusted {
                self.stop_key_move();
                if changed {
                    self.sync_toolbar_after_editor_change();
                    return PinResponse::Repaint;
                }
                return PinResponse::None;
            }
        }

        // 上下左右方向键：点按即时 1px（Shift 10px），长按经 240ms 死区后平滑加速至临界极速，多屏边缘严禁越界
        if !mods.ctrl && !mods.alt && !mods.win {
            if let Some(dir) = vk_to_move_direction(vk) {
                let (dx, dy, next_timer, pin_opt) = {
                    let mut s = self.state.borrow_mut();
                    if s.dragging_window.is_some() {
                        return PinResponse::None;
                    }
                    if !s.key_move.is_active() {
                        s.monitors = enumerate_monitors();
                        if let Some(h) = s.pin_handle {
                            s.key_move.set_frame_ms(h.recommended_key_move_frame_ms());
                        }
                    }
                    let now_us = s.now_us();
                    let ((dx, dy), next_timer) =
                        s.key_move.on_key_down(dir, is_repeat, mods.shift, now_us);
                    (dx, dy, next_timer, s.pin_handle)
                };
                if dx != 0 || dy != 0 {
                    let (blocked_x, blocked_y) = self.apply_keyboard_move_delta(dx, dy);
                    if blocked_x || blocked_y {
                        self.state
                            .borrow_mut()
                            .key_move
                            .clear_blocked_axis(blocked_x, blocked_y);
                    }
                }
                if let Some(h) = pin_opt {
                    h.set_key_move_timer(next_timer);
                }
                return PinResponse::None;
            }
        }

        match vk {
            VK_ESCAPE => {
                let step = {
                    let mut s = self.state.borrow_mut();
                    if s.editor.active_tool().is_some() {
                        s.editor.set_active_tool(None);
                        1u8
                    } else if let Some(tb) = s.toolbar_handle.take() {
                        s.toolbar_layout = None;
                        s.release_unpacked_raw();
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
                    self.close_to_stash()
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
            VK_PRIOR | VK_OEM_4 if !mods.ctrl && !mods.alt && !mods.win => {
                let (is_gallery, mgr_opt) = {
                    let s = self.state.borrow();
                    (
                        s.group_binding.as_ref().is_some_and(|b| b.is_gallery),
                        s.mgr.upgrade(),
                    )
                };
                if is_gallery {
                    if let Some(mgr) = mgr_opt {
                        let _ = PinWindowManager::step_gallery(&mgr, -1);
                    }
                }
                PinResponse::None
            }
            VK_NEXT | VK_OEM_6 if !mods.ctrl && !mods.alt && !mods.win => {
                let (is_gallery, mgr_opt) = {
                    let s = self.state.borrow();
                    (
                        s.group_binding.as_ref().is_some_and(|b| b.is_gallery),
                        s.mgr.upgrade(),
                    )
                };
                if is_gallery {
                    if let Some(mgr) = mgr_opt {
                        let _ = PinWindowManager::step_gallery(&mgr, 1);
                    }
                }
                PinResponse::None
            }
            _ => PinResponse::None,
        }
    }

    fn on_key_up(&mut self, vk: u32, _mods: KeyModifiers) -> PinResponse {
        if let Some(dir) = vk_to_move_direction(vk) {
            let (next_timer, pin_opt) = {
                let mut s = self.state.borrow_mut();
                let now_us = s.now_us();
                let next_timer = s.key_move.on_key_up(dir, now_us);
                (next_timer, s.pin_handle)
            };
            if let Some(h) = pin_opt {
                h.set_key_move_timer(next_timer);
            }
        }
        PinResponse::None
    }

    fn on_focus_lost(&mut self) -> PinResponse {
        self.stop_key_move();
        PinResponse::None
    }

    fn on_char(&mut self, ch: char) -> PinResponse {
        if self.state.borrow_mut().editor.push_text_char(ch) {
            PinResponse::Repaint
        } else {
            PinResponse::None
        }
    }

    fn on_destroyed(&mut self) {
        let (pid, tb_to_close, stash_snapshot, mgr_opt) = {
            let mut s = self.state.borrow_mut();
            let tb = s.toolbar_handle.take();
            s.toolbar_layout = None;
            s.cached_mosaic = None;
            s.release_unpacked_raw();

            // 仅内置默认分组的内存 QOI 贴图走「关闭暂存」；持久化分组已安全落盘无需重复进内存暂存队列
            let snapshot = if s.stash_on_destroy && s.group_binding.is_none() {
                if let PinImageBacking::MemoryQoi(ref mut c) = s.backing {
                    if !c.is_empty() {
                        let img = std::mem::replace(c, CompactBgraImage::empty());
                        let editor = std::mem::take(&mut s.editor);
                        Some(ClosedPinSnapshot {
                            image: img,
                            transform: s.transform,
                            editor,
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                if let PinImageBacking::MemoryQoi(ref mut c) = s.backing {
                    c.clear_and_shrink();
                }
                None
            };
            (s.pin_id, tb, snapshot, s.mgr.upgrade())
        };

        if let Some(tb) = tb_to_close {
            tb.close();
        }
        if let Some(mgr) = mgr_opt {
            if let Some(snap) = stash_snapshot {
                mgr.borrow_mut().on_pin_closed_to_stash(pid, snap);
            } else {
                mgr.borrow_mut().on_pin_permanently_destroyed(pid);
            }
        }
    }
}

/// 附着在桌面贴图下方的浮动工具栏控制器（直接复用共享 `paint_annotation_toolbar`）
struct PinToolbarController {
    state: Weak<RefCell<PinSessionState>>,
    hovered: Option<ToolbarAction>,
    dragging_slider: bool,
}

impl FloatingToolbarDelegate for PinToolbarController {
    fn on_paint(&mut self, canvas: &mut dyn Canvas2D, _width_px: u32, _height_px: u32) {
        let Some(rc) = self.state.upgrade() else {
            return;
        };
        let s = rc.borrow();
        if let Some(layout) = s.toolbar_layout.as_ref() {
            let loc = s.locale.borrow();
            let tooltip_text = self
                .hovered
                .and_then(|act| act.tooltip_key(ToolbarMode::PinEdit))
                .map(|k| loc.get(k));
            paint_annotation_toolbar(canvas, layout, self.hovered, tooltip_text);
        }
    }

    fn on_mouse_move(&mut self, local_pt: DipPoint) -> (bool, bool) {
        let Some(rc) = self.state.upgrade() else {
            return (false, false);
        };
        if self.dragging_slider {
            let (changed, pin_h, next_th) = {
                let mut s = rc.borrow_mut();
                let next_th = s
                    .toolbar_layout
                    .as_ref()
                    .and_then(|l| l.size_slider_drag_local_x(local_pt.x));
                if let Some(th) = next_th {
                    if s.editor.thickness() != th {
                        s.editor.set_thickness(th);
                        let _ = s.recompute_toolbar_layout();
                        (true, s.pin_handle, Some(th))
                    } else {
                        (false, None, Some(th))
                    }
                } else {
                    (false, None, None)
                }
            };
            if let Some(th) = next_th {
                self.hovered = Some(ToolbarAction::SelectThickness(th));
            }
            if let Some(h) = pin_h {
                h.repaint();
            }
            return (changed, true);
        }

        let hit = rc
            .borrow()
            .toolbar_layout
            .as_ref()
            .and_then(|l| l.hover_test_local(local_pt));
        let next = hit.map(|(act, _)| act);
        let interactive = hit.is_some_and(|(_, enabled)| enabled);
        if next != self.hovered {
            self.hovered = next;
            (true, interactive)
        } else {
            (false, interactive)
        }
    }

    fn on_mouse_leave(&mut self) -> bool {
        if self.dragging_slider {
            return false;
        }
        self.hovered.take().is_some()
    }

    fn on_left_down(&mut self, local_pt: DipPoint) -> bool {
        let Some(rc) = self.state.upgrade() else {
            return false;
        };
        let hit_th = rc
            .borrow()
            .toolbar_layout
            .as_ref()
            .and_then(|l| l.size_slider_hit_local(local_pt));
        if let Some(th) = hit_th {
            self.dragging_slider = true;
            self.hovered = Some(ToolbarAction::SelectThickness(th));
            let pin_h = {
                let mut s = rc.borrow_mut();
                s.editor.set_thickness(th);
                let _ = s.recompute_toolbar_layout();
                s.pin_handle
            };
            if let Some(h) = pin_h {
                h.repaint();
            }
            return true;
        }
        false
    }

    fn on_left_up(&mut self, local_pt: DipPoint) -> ToolbarResponse {
        let Some(rc) = self.state.upgrade() else {
            return ToolbarResponse::CloseToolbar;
        };
        if self.dragging_slider {
            self.dragging_slider = false;
            let pin_h = {
                let mut s = rc.borrow_mut();
                if let Some(th) = s
                    .toolbar_layout
                    .as_ref()
                    .and_then(|l| l.size_slider_drag_local_x(local_pt.x))
                {
                    self.hovered = Some(ToolbarAction::SelectThickness(th));
                    if s.editor.thickness() != th {
                        s.editor.set_thickness(th);
                        let _ = s.recompute_toolbar_layout();
                    }
                }
                s.pin_handle
            };
            if let Some(h) = pin_h {
                h.repaint();
            }
            return ToolbarResponse::Repaint;
        }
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
                    s.release_unpacked_raw();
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
