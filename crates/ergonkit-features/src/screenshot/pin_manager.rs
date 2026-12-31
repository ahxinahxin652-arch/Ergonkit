//! 桌面悬浮贴图管理器（PinWindowManager）
//!
//! @description 统一管理活跃桌面贴图窗口、内置默认分组纯内存 QOI 暂存恢复，以及非默认持久化分组的
//!              Plan B 单窗画册（严格 O(1) 显存原地换图、独立钉出副本、跨组迁移、磁盘删除自愈与切组显存回收）
//! @author Ahxin
//! @date 2026-12-31

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ergonkit_core::common::{
    Clock, ErgonError, ErgonResult, LocaleCatalog, LogDomain, LogLevel, MonitorInfo,
    PhysicalPoint, PhysicalSize,
};
use ergonkit_core::screenshot::{
    AnnotationEditor, BgraImage, CompactBgraImage, PinGroupItem, PinTransformState,
    DEFAULT_GROUP_ID,
};
use ergonkit_platform::diagnostics::{
    sample_resource_health, trim_working_set_if_idle, AsyncLogger,
};
use ergonkit_platform::graphics::{
    clipboard_sequence_number, read_image_from_clipboard, read_png_file,
};
use ergonkit_platform::win32::{PinGroupStore, PinWindowHandle, SystemClock};

use super::pin_session::{
    spawn_disk_pin_session_window, spawn_pin_session_window, spawn_pin_session_window_with_state,
    PinGalleryHandle, PinGroupBinding,
};

/// 已关闭暂存队列最大条数上限（FIFO 淘汰最旧暂存防止长期运行内存无界增长）
const MAX_STASHED_PINS: usize = 12;
/// 已关闭暂存队列总压缩字节上限（16 MB QOI 压缩预算 ≈ 20-40 张全屏图）
const MAX_STASHED_BYTES: usize = 16 * 1024 * 1024;

/// 已关闭（暂存可恢复）贴图快照（仅用于默认分组，存储 QOI 无损紧凑压缩图像）
pub struct ClosedPinSnapshot {
    pub image: CompactBgraImage,
    pub transform: PinTransformState,
    pub editor: AnnotationEditor,
}

fn evict_stash_overflow(
    stash: &mut Vec<ClosedPinSnapshot>,
    max_count: usize,
    max_bytes: usize,
) -> usize {
    let mut evicted = 0usize;
    let mut total_bytes: usize = stash.iter().map(|s| s.image.compressed_bytes()).sum();
    while stash.len() > 1 && (stash.len() > max_count || total_bytes > max_bytes) {
        let removed = stash.remove(0);
        total_bytes = total_bytes.saturating_sub(removed.image.compressed_bytes());
        evicted += 1;
    }
    if evicted > 0 {
        stash.shrink_to_fit();
    }
    evicted
}

/// 最近一次由本程序截图写入剪贴板的上下文快照（供原位贴图与防跨组误持久化判定）
#[derive(Debug, Clone)]
struct LastCopiedCapture {
    clipboard_seq: u32,
    origin: PhysicalPoint,
    paste_count: u32,
    captured_group_id: String,
    persisted_item_id: Option<u64>,
}

/// Plan B 单窗画册槽位（同一时刻至多 1 个画册主窗，严格 O(1) 显存封顶）
struct ActiveGallerySlot {
    pin_id: u64,
    group_id: String,
    handle: PinWindowHandle,
    control: PinGalleryHandle,
}

/// 桌面贴图窗口全局管理器
///
/// @description 维护默认分组内存暂存队列、非默认分组 Plan B 单窗画册与所有活跃贴图句柄表；
///              切组自动关闭旧组画册释放显存，活跃归零时自动修剪进程工作集并写资源审计日志
/// @author Ahxin
/// @date 2026-12-31
pub struct PinWindowManager {
    next_id: u64,
    active: HashMap<u64, PinWindowHandle>,
    controls: HashMap<u64, PinGalleryHandle>,
    active_gallery: Option<ActiveGallerySlot>,
    closed_stash: Vec<ClosedPinSnapshot>,
    cascade_index: u32,
    last_copied_capture: Option<LastCopiedCapture>,
    last_pinned_clipboard_seq: u32,
    group_store: Rc<RefCell<PinGroupStore>>,
    logger: AsyncLogger,
    locale: Rc<RefCell<LocaleCatalog>>,
}

impl PinWindowManager {
    pub fn new(
        logger: AsyncLogger,
        locale: Rc<RefCell<LocaleCatalog>>,
        group_store: Rc<RefCell<PinGroupStore>>,
    ) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            next_id: 1,
            active: HashMap::new(),
            controls: HashMap::new(),
            active_gallery: None,
            closed_stash: Vec::new(),
            cascade_index: 0,
            last_copied_capture: None,
            last_pinned_clipboard_seq: 0,
            group_store,
            logger,
            locale,
        }))
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn closed_count(&self) -> usize {
        self.closed_stash.len()
    }

    /// 共享当前进程唯一的单语言资源池句柄（零拷贝、零额外内存）
    pub fn locale(&self) -> Rc<RefCell<LocaleCatalog>> {
        Rc::clone(&self.locale)
    }

    /// 共享贴图分组磁盘持久化存储句柄
    pub fn group_store(&self) -> Rc<RefCell<PinGroupStore>> {
        Rc::clone(&self.group_store)
    }

    /// 记录最近一次截图写入剪贴板时的序列号、原始屏幕坐标及是否已持久化入组
    pub fn record_copied_capture(
        &mut self,
        clipboard_seq: u32,
        origin: PhysicalPoint,
        captured_group_id: String,
        persisted_item_id: Option<u64>,
    ) {
        self.last_copied_capture = Some(LastCopiedCapture {
            clipboard_seq,
            origin,
            paste_count: 0,
            captured_group_id,
            persisted_item_id,
        });
    }

    /// 切换激活分组时，自动关闭旧非默认组的画册窗口并释放其 GPU 表面（磁盘已持久化，零丢失）
    pub fn on_active_group_switched(&mut self, new_group_id: &str) {
        let to_close = self
            .active_gallery
            .as_ref()
            .filter(|slot| slot.group_id != new_group_id)
            .map(|slot| (slot.pin_id, slot.group_id.clone(), slot.handle));

        if let Some((pid, old_gid, handle)) = to_close {
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "gallery_auto_closed_on_group_switch pin_id={pid} from={old_gid} to={new_group_id}"
                ),
            );
            handle.close();
        }
    }

    /// 清空或删除指定分组时，如画册窗正显示该分组则同步关闭释放资源
    pub fn close_gallery_for_group(&mut self, group_id: &str) {
        let to_close = self
            .active_gallery
            .as_ref()
            .filter(|slot| slot.group_id == group_id)
            .map(|slot| slot.handle);
        if let Some(h) = to_close {
            h.close();
        }
    }

    /// 在指定虚拟桌面物理坐标原位创建默认分组纯内存贴图
    pub fn create_pin_at(
        mgr_rc: &Rc<RefCell<Self>>,
        image: BgraImage,
        origin: PhysicalPoint,
    ) -> ErgonResult<u64> {
        let (pin_id, logger, locale) = {
            let mut mgr = mgr_rc.borrow_mut();
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.saturating_add(1);
            (id, mgr.logger.clone(), Rc::clone(&mgr.locale))
        };

        let w = image.width;
        let h = image.height;
        let (handle, control) = spawn_pin_session_window(
            pin_id,
            image,
            origin,
            Rc::downgrade(mgr_rc),
            logger,
            locale,
        )?;
        {
            let mut mgr = mgr_rc.borrow_mut();
            mgr.active.insert(pin_id, handle);
            mgr.controls.insert(pin_id, control);
            mgr.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "pin_created id={pin_id} size={w}x{h} origin=({},{}) active={}",
                    origin.x,
                    origin.y,
                    mgr.active.len()
                ),
            );
        }
        Ok(pin_id)
    }

    /// 截图遮罩直接点击「贴图」/ 按贴图热键：默认组走纯内存贴图，非默认组异步落盘并走 Plan B 单窗画册显示
    pub fn pin_captured_selection(
        mgr_rc: &Rc<RefCell<Self>>,
        image: BgraImage,
        origin: PhysicalPoint,
    ) -> ErgonResult<u64> {
        let (store_rc, active_gid, active_gname, is_default) = {
            let mgr = mgr_rc.borrow();
            let st_rc = Rc::clone(&mgr.group_store);
            let (gid, gname, is_def) = {
                let st = st_rc.borrow();
                let grp = st.active_group();
                (grp.id.clone(), grp.name.clone(), grp.is_default)
            };
            (st_rc, gid, gname, is_def)
        };

        if is_default {
            return Self::create_pin_at(mgr_rc, image, origin);
        }

        // 后台异步编码 PNG 落盘，主线程零等待直接上屏画册窗
        let compact_for_bg = CompactBgraImage::encode(&image);
        let dt = SystemClock::new().local_datetime();
        let stamp = dt.format_file_stamp();
        let created_ms = dt.to_sortable_stamp();
        let persisted = {
            let mut st = store_rc.borrow_mut();
            let item = st.append_compact_image(&active_gid, compact_for_bg, origin, &stamp, created_ms);
            item.map(|it| {
                let total = st.registry().group_item_count(&active_gid);
                let path = st.item_path(&active_gid, &it.file_name);
                (it, path, total.saturating_sub(1), total)
            })
        };

        if let Some((item, path, idx, total)) = persisted {
            Self::show_or_reuse_gallery_window(
                mgr_rc,
                &active_gid,
                &active_gname,
                &item,
                path,
                image,
                idx,
                total,
                Some(origin),
            )
        } else {
            Self::create_pin_at(mgr_rc, image, origin)
        }
    }

    /// 全局贴图热键（F3）统一入口：
    /// - 内置默认分组：纯剪贴板贴图（不落盘）；
    /// - 非默认分组（Plan B 单窗画册）：
    ///   1) 剪贴板有刚截/新复制图 → 显示该最新图（复用现有画册窗零新建 HWND）；
    ///   2) 切到该组未截图 → 打开该组画册窗显示上次停留/最新图；
    ///   3) 画册窗已打开且再按 F3 → 在当前窗口原地无缝翻到上一张（严格 O(1) 恒定内存）
    pub fn pin_or_step_active_group(
        mgr_rc: &Rc<RefCell<Self>>,
        monitors: &[MonitorInfo],
    ) -> ErgonResult<u64> {
        let (store_rc, active_gid, active_gname, is_default) = {
            let mgr = mgr_rc.borrow();
            let st_rc = Rc::clone(&mgr.group_store);
            let (gid, gname, is_def) = {
                let st = st_rc.borrow();
                let grp = st.active_group();
                (grp.id.clone(), grp.name.clone(), grp.is_default)
            };
            (st_rc, gid, gname, is_def)
        };

        if is_default {
            return Self::create_pin_from_clipboard(mgr_rc, monitors);
        }

        let current_seq = clipboard_sequence_number();
        let (is_fresh_clip, matching_capture) = {
            let mgr = mgr_rc.borrow();
            let fresh = current_seq != 0 && current_seq != mgr.last_pinned_clipboard_seq;
            let matched = mgr.last_copied_capture.as_ref().and_then(|rec| {
                if rec.clipboard_seq == current_seq && current_seq != 0 {
                    Some((
                        rec.captured_group_id.clone(),
                        rec.persisted_item_id,
                        rec.origin,
                    ))
                } else {
                    None
                }
            });
            (fresh, matched)
        };

        // 路径 1：剪贴板正是刚刚在当前非默认分组截取的图（已在磁盘持久化，直接原位打开/切换画册窗，不重复落盘）
        if is_fresh_clip {
            if let Some((cap_gid, Some(item_id), cap_origin)) = matching_capture.as_ref() {
                if cap_gid == &active_gid {
                    mgr_rc.borrow_mut().last_pinned_clipboard_seq = current_seq;
                    let located = {
                        let mut st = store_rc.borrow_mut();
                        st.locate_item(&active_gid, *item_id)
                            .map(|(idx, total, it)| {
                                let path = st.item_path(&active_gid, &it.file_name);
                                (idx, total, it, path)
                            })
                    };
                    if let Some((idx, total, item, path)) = located {
                        let img = read_image_from_clipboard(None).or_else(|_| {
                            store_rc.borrow_mut().read_disk_image(&path)
                        })?;
                        return Self::show_or_reuse_gallery_window(
                            mgr_rc,
                            &active_gid,
                            &active_gname,
                            &item,
                            path,
                            img,
                            idx,
                            total,
                            Some(*cap_origin),
                        );
                    }
                }
            } else if matching_capture.is_none() {
                // 路径 2：外部应用（微信/浏览器等）刚复制了新图片 → 自动持久化入当前组并在画册窗显示
                if let Ok(ext_img) = read_image_from_clipboard(None) {
                    mgr_rc.borrow_mut().last_pinned_clipboard_seq = current_seq;
                    let origin = Self::compute_centered_origin(
                        mgr_rc,
                        PhysicalSize::new(ext_img.width, ext_img.height),
                        monitors,
                    );
                    let compact_for_bg = CompactBgraImage::encode(&ext_img);
                    let dt = SystemClock::new().local_datetime();
                    let stamp = dt.format_file_stamp();
                    let created_ms = dt.to_sortable_stamp();
                    let persisted = {
                        let mut st = store_rc.borrow_mut();
                        st.append_compact_image(
                            &active_gid,
                            compact_for_bg,
                            origin,
                            &stamp,
                            created_ms,
                        )
                        .map(|it| {
                            let total = st.registry().group_item_count(&active_gid);
                            let path = st.item_path(&active_gid, &it.file_name);
                            (it, path, total.saturating_sub(1), total)
                        })
                    };
                    if let Some((item, path, idx, total)) = persisted {
                        return Self::show_or_reuse_gallery_window(
                            mgr_rc,
                            &active_gid,
                            &active_gname,
                            &item,
                            path,
                            ext_img,
                            idx,
                            total,
                            Some(origin),
                        );
                    }
                }
            }
        }

        // 路径 3：切到非默认分组未截图（或连续按 F3）→ Plan B 单窗画册打开或原地循环翻页
        let gallery_already_open = mgr_rc
            .borrow()
            .active_gallery
            .as_ref()
            .is_some_and(|slot| slot.group_id == active_gid);

        if gallery_already_open {
            Self::step_gallery(mgr_rc, -1)?;
            let pid = mgr_rc
                .borrow()
                .active_gallery
                .as_ref()
                .map_or(0, |s| s.pin_id);
            return Ok(pid);
        }

        let loaded = store_rc
            .borrow_mut()
            .load_current_gallery_item(&active_gid)?;
        let Some((idx, total, item, img)) = loaded else {
            return Err(ErgonError::Graphics(format!(
                "分组「{active_gname}」暂无已保存的图片"
            )));
        };
        let path = store_rc.borrow().item_path(&active_gid, &item.file_name);
        let origin = Self::pick_safe_origin_for_item(&item, monitors);
        Self::show_or_reuse_gallery_window(
            mgr_rc,
            &active_gid,
            &active_gname,
            &item,
            path,
            img,
            idx,
            total,
            Some(origin),
        )
    }

    /// Plan B 单窗画册翻页：在现有唯一 HWND 内原地替换 GPU 纹理，严格 O(1) 显存、零新建窗
    pub fn step_gallery(mgr_rc: &Rc<RefCell<Self>>, delta: isize) -> ErgonResult<()> {
        let (store_rc, gid, gname, control) = {
            let mgr = mgr_rc.borrow();
            let Some(slot) = mgr.active_gallery.as_ref() else {
                return Ok(());
            };
            let st_rc = Rc::clone(&mgr.group_store);
            let gname = st_rc
                .borrow()
                .registry()
                .group_by_id(&slot.group_id)
                .map(|g| g.name.clone())
                .unwrap_or_default();
            (st_rc, slot.group_id.clone(), gname, slot.control.clone())
        };

        let stepped = store_rc
            .borrow_mut()
            .step_and_load_gallery_item(&gid, delta)?;
        let Some((idx, total, item, img)) = stepped else {
            return Ok(());
        };
        let path = store_rc.borrow().item_path(&gid, &item.file_name);
        control.replace_image_in_place(&gid, &gname, &item, path, img, idx, total, None)?;
        mgr_rc.borrow().logger.log(
            LogLevel::Info,
            LogDomain::Pin,
            &format!(
                "gallery_step_inplace group={gid} pos={}/{total} item_id={}",
                idx + 1,
                item.id
            ),
        );
        Ok(())
    }

    /// 从 Plan B 画册窗独立钉出一张副本（共享磁盘 PNG 路径，零重复写盘、零 CPU 像素拷贝）
    pub fn detach_gallery_copy(mgr_rc: &Rc<RefCell<Self>>, src_pin_id: u64) -> ErgonResult<u64> {
        let (snapshot, store_rc, logger, locale) = {
            let mgr = mgr_rc.borrow();
            let ctrl = mgr
                .controls
                .get(&src_pin_id)
                .cloned()
                .ok_or_else(|| ErgonError::Graphics(String::from("源贴图不存在")))?;
            let snap = ctrl
                .snapshot_for_detach()
                .ok_or_else(|| ErgonError::Graphics(String::from("仅支持独立钉出磁盘分组画册图")))?;
            (
                snap,
                Rc::clone(&mgr.group_store),
                mgr.logger.clone(),
                Rc::clone(&mgr.locale),
            )
        };

        let (path, _w, _h, file_bytes, origin, group_id, item_id) = snapshot;
        let img = store_rc.borrow_mut().read_disk_image(&path)?;
        let gname = store_rc
            .borrow()
            .registry()
            .group_by_id(&group_id)
            .map(|g| g.name.clone())
            .unwrap_or_default();

        let pin_id = {
            let mut mgr = mgr_rc.borrow_mut();
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.saturating_add(1);
            id
        };

        let binding = PinGroupBinding {
            group_id: group_id.clone(),
            item_id,
            is_gallery: false,
            index: 0,
            total: 1,
        };
        let (handle, control) = spawn_disk_pin_session_window(
            pin_id,
            img,
            origin,
            path,
            file_bytes,
            binding,
            &gname,
            Rc::downgrade(mgr_rc),
            logger,
            locale,
        )?;
        {
            let mut mgr = mgr_rc.borrow_mut();
            mgr.active.insert(pin_id, handle);
            mgr.controls.insert(pin_id, control);
            mgr.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("gallery_detached_copy src={src_pin_id} new={pin_id} group={group_id}"),
            );
        }
        Ok(pin_id)
    }

    /// 贴图右键「分组 ▶ 移入其他分组」（支持默认组临时贴图一键“转正”落盘，或持久化组间零重编码迁移）
    pub fn move_pin_to_group_index(
        mgr_rc: &Rc<RefCell<Self>>,
        pin_id: u64,
        group_idx: usize,
    ) -> ErgonResult<()> {
        let (store_rc, control, target_meta) = {
            let mgr = mgr_rc.borrow();
            let ctrl = mgr
                .controls
                .get(&pin_id)
                .cloned()
                .ok_or_else(|| ErgonError::Graphics(String::from("贴图不存在")))?;
            let st_rc = Rc::clone(&mgr.group_store);
            let target = st_rc
                .borrow()
                .registry()
                .groups()
                .get(group_idx)
                .cloned()
                .ok_or_else(|| ErgonError::Config(String::from("目标分组不存在")))?;
            (st_rc, ctrl, target)
        };

        let cur_binding = control.binding();
        let src_gid = cur_binding
            .as_ref()
            .map_or(DEFAULT_GROUP_ID.to_string(), |b| b.group_id.clone());
        if src_gid == target_meta.id {
            return Ok(());
        }

        if src_gid == DEFAULT_GROUP_ID {
            // 默认组内存贴图 → 转正落盘到目标持久化分组，并立刻释放内存 QOI！
            let (compact, origin) = control
                .export_compact_and_origin()
                .ok_or_else(|| ErgonError::Graphics(String::from("无法读取贴图图像数据")))?;
            let dt = SystemClock::new().local_datetime();
            let stamp = dt.format_file_stamp();
            let created_ms = dt.to_sortable_stamp();
            let added = {
                let mut st = store_rc.borrow_mut();
                st.append_compact_image(&target_meta.id, compact, origin, &stamp, created_ms)
                    .map(|it| {
                        let total = st.registry().group_item_count(&target_meta.id);
                        let path = st.item_path(&target_meta.id, &it.file_name);
                        (it, path, total.saturating_sub(1), total)
                    })
            };
            if let Some((item, path, idx, total)) = added {
                control.bind_to_disk_group(
                    PinGroupBinding {
                        group_id: target_meta.id.clone(),
                        item_id: item.id,
                        is_gallery: false,
                        index: idx,
                        total,
                    },
                    &target_meta.name,
                    path,
                    item.file_bytes,
                );
                mgr_rc.borrow().logger.log(
                    LogLevel::Info,
                    LogDomain::Pin,
                    &format!(
                        "pin_promoted_to_group pin_id={pin_id} dst={} item_id={}",
                        target_meta.id, item.id
                    ),
                );
            }
        } else if target_meta.is_default {
            // 持久化分组 → 移回默认组（转为纯内存 QOI 并移除磁盘文件）
            let (compact, _) = control
                .export_compact_and_origin()
                .ok_or_else(|| ErgonError::Graphics(String::from("无法读取磁盘贴图")))?;
            if let Some(ref b) = cur_binding {
                let _ = store_rc.borrow_mut().delete_item(&b.group_id, b.item_id);
            }
            control.bind_to_default_memory(compact);
            let mut mgr = mgr_rc.borrow_mut();
            if mgr
                .active_gallery
                .as_ref()
                .is_some_and(|s| s.pin_id == pin_id)
            {
                mgr.active_gallery = None;
            }
        } else if let Some(ref b) = cur_binding {
            // 持久化分组 A → 持久化分组 B（磁盘文件零重编码移动）
            let moved = {
                let mut st = store_rc.borrow_mut();
                st.move_item_between_groups(&b.group_id, &target_meta.id, b.item_id)
                    .map(|it| {
                        let total = st.registry().group_item_count(&target_meta.id);
                        let path = st.item_path(&target_meta.id, &it.file_name);
                        (it, path, total.saturating_sub(1), total)
                    })
            };
            if let Some((item, path, idx, total)) = moved {
                if b.is_gallery {
                    // 画册窗移走了当前图：尝试让画册窗原地显示原组下一张图；原组已空则直接绑定到新组
                    let next_in_src = store_rc
                        .borrow_mut()
                        .load_current_gallery_item(&b.group_id)
                        .ok()
                        .flatten();
                    if let Some((nidx, ntotal, nitem, nimg)) = next_in_src {
                        let src_name = store_rc
                            .borrow()
                            .registry()
                            .group_by_id(&b.group_id)
                            .map(|g| g.name.clone())
                            .unwrap_or_default();
                        let npath = store_rc.borrow().item_path(&b.group_id, &nitem.file_name);
                        let _ = control.replace_image_in_place(
                            &b.group_id,
                            &src_name,
                            &nitem,
                            npath,
                            nimg,
                            nidx,
                            ntotal,
                            None,
                        );
                    } else {
                        control.bind_to_disk_group(
                            PinGroupBinding {
                                group_id: target_meta.id.clone(),
                                item_id: item.id,
                                is_gallery: false,
                                index: idx,
                                total,
                            },
                            &target_meta.name,
                            path,
                            item.file_bytes,
                        );
                        let mut mgr = mgr_rc.borrow_mut();
                        if mgr
                            .active_gallery
                            .as_ref()
                            .is_some_and(|s| s.pin_id == pin_id)
                        {
                            mgr.active_gallery = None;
                        }
                    }
                } else {
                    control.bind_to_disk_group(
                        PinGroupBinding {
                            group_id: target_meta.id.clone(),
                            item_id: item.id,
                            is_gallery: false,
                            index: idx,
                            total,
                        },
                        &target_meta.name,
                        path,
                        item.file_bytes,
                    );
                }
            }
        }
        Ok(())
    }

    /// 从持久化分组磁盘彻底删除当前贴图：若画册窗还有剩余图片则原地切换下一张并返回 `true`（保持窗口不关）；否则返回 `false` 由调用方关窗
    pub fn delete_persisted_pin_item(mgr_rc: &Rc<RefCell<Self>>, pin_id: u64) -> bool {
        let (store_rc, control, binding) = {
            let mgr = mgr_rc.borrow();
            let Some(ctrl) = mgr.controls.get(&pin_id).cloned() else {
                return false;
            };
            let Some(b) = ctrl.binding() else {
                return false;
            };
            (Rc::clone(&mgr.group_store), ctrl, b)
        };

        let _ = store_rc
            .borrow_mut()
            .delete_item(&binding.group_id, binding.item_id);
        mgr_rc.borrow().logger.log(
            LogLevel::Info,
            LogDomain::Pin,
            &format!(
                "pin_deleted_from_group pin_id={pin_id} group={} item_id={}",
                binding.group_id, binding.item_id
            ),
        );

        if !binding.is_gallery {
            return false;
        }

        let next = store_rc
            .borrow_mut()
            .load_current_gallery_item(&binding.group_id)
            .ok()
            .flatten();
        let Some((idx, total, item, img)) = next else {
            return false;
        };
        let gname = store_rc
            .borrow()
            .registry()
            .group_by_id(&binding.group_id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        let path = store_rc
            .borrow()
            .item_path(&binding.group_id, &item.file_name);
        control
            .replace_image_in_place(&binding.group_id, &gname, &item, path, img, idx, total, None)
            .is_ok()
    }

    /// 从系统剪贴板读取图像并创建默认分组桌面贴图（原位或主屏居中）
    pub fn create_pin_from_clipboard(
        mgr_rc: &Rc<RefCell<Self>>,
        monitors: &[MonitorInfo],
    ) -> ErgonResult<u64> {
        let image = read_image_from_clipboard(None)?;
        let current_seq = clipboard_sequence_number();

        let origin = {
            let mut mgr = mgr_rc.borrow_mut();
            mgr.last_pinned_clipboard_seq = current_seq;
            if let Some(ref mut rec) = mgr.last_copied_capture {
                if rec.clipboard_seq == current_seq && current_seq != 0 {
                    let shift = (rec.paste_count % 6) as i32 * 24;
                    rec.paste_count = rec.paste_count.wrapping_add(1);
                    Some(PhysicalPoint::new(
                        rec.origin.x + shift,
                        rec.origin.y + shift,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let final_origin = match origin {
            Some(o) => o,
            None => Self::compute_centered_origin(
                mgr_rc,
                PhysicalSize::new(image.width, image.height),
                monitors,
            ),
        };

        Self::create_pin_at(mgr_rc, image, final_origin)
    }

    #[allow(clippy::too_many_arguments)]
    fn show_or_reuse_gallery_window(
        mgr_rc: &Rc<RefCell<Self>>,
        group_id: &str,
        group_name: &str,
        item: &PinGroupItem,
        path: std::path::PathBuf,
        image: BgraImage,
        index: usize,
        total: usize,
        prefer_origin: Option<PhysicalPoint>,
    ) -> ErgonResult<u64> {
        // 若已有同组画册主窗存活，严格复用该 HWND 原地换图（零新窗口、O(1) 显存！）
        let existing = {
            let mgr = mgr_rc.borrow();
            mgr.active_gallery
                .as_ref()
                .filter(|s| s.group_id == group_id)
                .map(|s| (s.pin_id, s.control.clone()))
        };
        if let Some((pid, control)) = existing {
            if control
                .replace_image_in_place(
                    group_id,
                    group_name,
                    item,
                    path.clone(),
                    image,
                    index,
                    total,
                    prefer_origin,
                )
                .is_ok()
            {
                return Ok(pid);
            }
            // 若罕见异常导致复用失败则重新读盘走新建流程
            let reloaded = read_png_file(&path)?;
            return Self::spawn_new_gallery_window(
                mgr_rc,
                group_id,
                group_name,
                item,
                path,
                reloaded,
                index,
                total,
                prefer_origin.unwrap_or(item.origin),
            );
        }

        // 若此前存在其他组的画册主窗，先关闭它释放显存
        let stale_other = {
            let mgr = mgr_rc.borrow();
            mgr.active_gallery
                .as_ref()
                .filter(|s| s.group_id != group_id)
                .map(|s| s.handle)
        };
        if let Some(h) = stale_other {
            h.close();
        }

        Self::spawn_new_gallery_window(
            mgr_rc,
            group_id,
            group_name,
            item,
            path,
            image,
            index,
            total,
            prefer_origin.unwrap_or(item.origin),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_new_gallery_window(
        mgr_rc: &Rc<RefCell<Self>>,
        group_id: &str,
        group_name: &str,
        item: &PinGroupItem,
        path: std::path::PathBuf,
        image: BgraImage,
        index: usize,
        total: usize,
        origin: PhysicalPoint,
    ) -> ErgonResult<u64> {
        let (pin_id, logger, locale) = {
            let mut mgr = mgr_rc.borrow_mut();
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.saturating_add(1);
            (id, mgr.logger.clone(), Rc::clone(&mgr.locale))
        };

        let binding = PinGroupBinding {
            group_id: group_id.to_string(),
            item_id: item.id,
            is_gallery: true,
            index,
            total,
        };
        let w = image.width;
        let h = image.height;
        let (handle, control) = spawn_disk_pin_session_window(
            pin_id,
            image,
            origin,
            path,
            item.file_bytes,
            binding,
            group_name,
            Rc::downgrade(mgr_rc),
            logger,
            locale,
        )?;
        {
            let mut mgr = mgr_rc.borrow_mut();
            mgr.active.insert(pin_id, handle);
            mgr.controls.insert(pin_id, control.clone());
            mgr.active_gallery = Some(ActiveGallerySlot {
                pin_id,
                group_id: group_id.to_string(),
                handle,
                control,
            });
            mgr.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "gallery_pin_created id={pin_id} group={group_id} pos={}/{total} size={w}x{h}",
                    index + 1
                ),
            );
        }
        Ok(pin_id)
    }

    fn compute_centered_origin(
        mgr_rc: &Rc<RefCell<Self>>,
        size: PhysicalSize,
        monitors: &[MonitorInfo],
    ) -> PhysicalPoint {
        let offset = {
            let mut mgr = mgr_rc.borrow_mut();
            let step = (mgr.cascade_index % 6) as i32 * 24;
            mgr.cascade_index = mgr.cascade_index.wrapping_add(1);
            step
        };
        let primary = monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| monitors.first());
        if let Some(m) = primary {
            let centered = m.work_area.center_rect(size);
            PhysicalPoint::new(centered.left + offset, centered.top + offset)
        } else {
            PhysicalPoint::new(120 + offset, 120 + offset)
        }
    }

    fn pick_safe_origin_for_item(
        item: &PinGroupItem,
        monitors: &[MonitorInfo],
    ) -> PhysicalPoint {
        let target = item.origin;
        if monitors.iter().any(|m| m.bounds.contains(target)) {
            return target;
        }
        let primary = monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| monitors.first());
        if let Some(m) = primary {
            let centered = m
                .work_area
                .center_rect(PhysicalSize::new(item.width, item.height));
            PhysicalPoint::new(centered.left, centered.top)
        } else {
            PhysicalPoint::new(120, 120)
        }
    }

    /// 恢复全部已关闭（暂存）的默认分组桌面贴图
    pub fn restore_closed_pins(mgr_rc: &Rc<RefCell<Self>>) -> usize {
        let (stashed, logger, locale) = {
            let mut mgr = mgr_rc.borrow_mut();
            let list = std::mem::take(&mut mgr.closed_stash);
            (list, mgr.logger.clone(), Rc::clone(&mgr.locale))
        };
        let mut restored = 0usize;
        for snap in stashed {
            let pin_id = {
                let mut mgr = mgr_rc.borrow_mut();
                let id = mgr.next_id;
                mgr.next_id = mgr.next_id.saturating_add(1);
                id
            };
            match spawn_pin_session_window_with_state(
                pin_id,
                snap.image,
                snap.transform,
                snap.editor,
                Rc::downgrade(mgr_rc),
                logger.clone(),
                Rc::clone(&locale),
            ) {
                Ok((handle, control)) => {
                    let mut mgr = mgr_rc.borrow_mut();
                    mgr.active.insert(pin_id, handle);
                    mgr.controls.insert(pin_id, control);
                    restored += 1;
                }
                Err(e) => {
                    logger.log(
                        LogLevel::Error,
                        LogDomain::Pin,
                        &format!("pin_restore_failed err={e}"),
                    );
                }
            }
        }
        if restored > 0 {
            logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("pins_restored count={restored}"),
            );
        }
        restored
    }

    /// 彻底销毁全部桌面贴图（含默认分组已关闭暂存项，不影响磁盘已持久化的分组文件）并立即回收工作集内存
    pub fn destroy_all(&mut self) {
        let cleared_closed = self.closed_stash.len();
        self.closed_stash.clear();
        self.closed_stash.shrink_to_fit();

        let handles: Vec<PinWindowHandle> = self.active.values().copied().collect();
        for h in handles {
            h.close();
        }
        if self.active.is_empty() && cleared_closed > 0 {
            let _ = trim_working_set_if_idle();
            let health = sample_resource_health();
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "pins_destroyed_all cleared_closed={cleared_closed} private_ws_kb={} gdi={} user={}",
                    health.private_working_set_kb, health.gdi_objects, health.user_objects
                ),
            );
        }
    }

    /// 兼容退出清理入口（先排空后台磁盘写盘队列，再销毁全部贴图窗口）
    pub fn close_all(&mut self) {
        self.group_store.borrow_mut().flush_pending();
        self.destroy_all();
    }

    pub(crate) fn on_pin_closed_to_stash(&mut self, pin_id: u64, snapshot: ClosedPinSnapshot) {
        self.active.remove(&pin_id);
        self.controls.remove(&pin_id);
        if self
            .active_gallery
            .as_ref()
            .is_some_and(|s| s.pin_id == pin_id)
        {
            self.active_gallery = None;
        }
        let snap_bytes = snapshot.image.compressed_bytes();
        self.closed_stash.push(snapshot);
        let evicted =
            evict_stash_overflow(&mut self.closed_stash, MAX_STASHED_PINS, MAX_STASHED_BYTES);
        let total_stash_kb: usize = self
            .closed_stash
            .iter()
            .map(|s| s.image.compressed_bytes())
            .sum::<usize>()
            / 1024;
        let remaining = self.active.len();
        self.logger.log(
            LogLevel::Info,
            LogDomain::Pin,
            &format!(
                "pin_closed_to_stash id={pin_id} active={remaining} stashed={} snap_kb={} stash_total_kb={total_stash_kb} evicted={evicted}",
                self.closed_stash.len(),
                snap_bytes / 1024
            ),
        );
    }

    pub(crate) fn on_pin_permanently_destroyed(&mut self, pin_id: u64) {
        self.active.remove(&pin_id);
        self.controls.remove(&pin_id);
        if self
            .active_gallery
            .as_ref()
            .is_some_and(|s| s.pin_id == pin_id)
        {
            self.active_gallery = None;
        }
        let remaining = self.active.len();
        if remaining == 0 {
            let health = sample_resource_health();
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "pin_destroyed_idle last_id={pin_id} stashed={} private_ws_kb={} gdi={} user={}",
                    self.closed_stash.len(),
                    health.private_working_set_kb,
                    health.gdi_objects,
                    health.user_objects
                ),
            );
        } else {
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("pin_destroyed id={pin_id} remaining={remaining}"),
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn dummy_snapshot(w: u32, h: u32, seed: u8) -> ClosedPinSnapshot {
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for (i, px) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = ((i as u32).wrapping_mul(17) as u8).wrapping_add(seed);
            px[1] = ((i as u32).wrapping_mul(31) as u8).wrapping_add(seed);
            px[2] = ((i as u32).wrapping_mul(47) as u8).wrapping_add(seed);
            px[3] = 255;
        }
        let img = BgraImage::from_bgra(PhysicalPoint::new(0, 0), w, h, pixels).unwrap();
        let compact = CompactBgraImage::encode(&img);
        let transform = PinTransformState::new(PhysicalPoint::new(0, 0), PhysicalSize::new(w, h));
        ClosedPinSnapshot {
            image: compact,
            transform,
            editor: AnnotationEditor::new(),
        }
    }

    #[test]
    fn stash_evicts_oldest_entries_by_count_and_byte_budget() {
        let mut stash = vec![
            dummy_snapshot(32, 32, 1),
            dummy_snapshot(32, 32, 2),
            dummy_snapshot(32, 32, 3),
            dummy_snapshot(32, 32, 4),
        ];
        let evicted = evict_stash_overflow(&mut stash, 2, 1024 * 1024);
        assert_eq!(evicted, 2);
        assert_eq!(stash.len(), 2);

        let evicted2 = evict_stash_overflow(&mut stash, 10, 1);
        assert_eq!(evicted2, 1);
        assert_eq!(stash.len(), 1);
    }
}
