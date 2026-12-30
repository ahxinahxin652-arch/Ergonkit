//! 桌面悬浮贴图管理器（PinWindowManager）
//!
//! @description 统一管理所有活跃桌面贴图窗口的创建、快速截图剪贴板原位贴图记忆、
//!              「关闭」暂存与一键恢复、「销毁」永久释放及闲置工作集内存回收（已彻底移除鼠标穿透）
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ergonkit_core::common::{
    ErgonResult, LocaleCatalog, LogDomain, LogLevel, MonitorInfo, PhysicalPoint, PhysicalSize,
};
use ergonkit_core::screenshot::{
    AnnotationEditor, BgraImage, CompactBgraImage, PinTransformState,
};
use ergonkit_platform::diagnostics::{sample_resource_health, trim_process_working_set, AsyncLogger};
use ergonkit_platform::graphics::{clipboard_sequence_number, read_image_from_clipboard};
use ergonkit_platform::win32::PinWindowHandle;

use super::pin_session::{spawn_pin_session_window, spawn_pin_session_window_with_state};

/// 已关闭暂存队列最大条数上限（FIFO 淘汰最旧暂存防止长期运行内存无界增长）
const MAX_STASHED_PINS: usize = 12;
/// 已关闭暂存队列总压缩字节上限（16 MB QOI 压缩预算 ≈ 20-40 张全屏图）
const MAX_STASHED_BYTES: usize = 16 * 1024 * 1024;

/// 已关闭（暂存可恢复）贴图快照（存储 QOI 无损紧凑压缩图像，内存占用仅为原始位图 1/10~1/20）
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

/// 最近一次由本程序截图写入剪贴板的屏幕坐标快照（供紧随其后的快速贴图原位还原）
#[derive(Debug, Clone, Copy)]
struct LastCopiedCapture {
    clipboard_seq: u32,
    origin: PhysicalPoint,
    paste_count: u32,
}

/// 桌面贴图窗口全局管理器
///
/// @description 维护活跃贴图句柄表、已关闭暂存列表与最近一次截图原位记忆；活跃归零时自动修剪进程工作集并写资源审计日志
/// @author Ahxin
/// @date 2026-12-29
pub struct PinWindowManager {
    next_id: u64,
    active: HashMap<u64, PinWindowHandle>,
    closed_stash: Vec<ClosedPinSnapshot>,
    cascade_index: u32,
    last_copied_capture: Option<LastCopiedCapture>,
    logger: AsyncLogger,
    locale: Rc<RefCell<LocaleCatalog>>,
}

impl PinWindowManager {
    pub fn new(logger: AsyncLogger, locale: Rc<RefCell<LocaleCatalog>>) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            next_id: 1,
            active: HashMap::new(),
            closed_stash: Vec::new(),
            cascade_index: 0,
            last_copied_capture: None,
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

    /// 记录最近一次截图写入剪贴板时的序列号与原始屏幕坐标，供后续按贴图热键时原位贴图
    pub fn record_copied_capture(&mut self, clipboard_seq: u32, origin: PhysicalPoint) {
        self.last_copied_capture = Some(LastCopiedCapture {
            clipboard_seq,
            origin,
            paste_count: 0,
        });
    }

    /// 在指定虚拟桌面物理坐标原位创建桌面贴图（支持右键四分区菜单与浮动工具栏标注）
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
        let handle = spawn_pin_session_window(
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

    /// 从系统剪贴板读取图像并创建桌面贴图：若剪贴板仍为刚截取的图像则原位贴图，否则主屏工作区居中
    pub fn create_pin_from_clipboard(
        mgr_rc: &Rc<RefCell<Self>>,
        monitors: &[MonitorInfo],
    ) -> ErgonResult<u64> {
        let image = read_image_from_clipboard(None)?;
        let current_seq = clipboard_sequence_number();

        let origin = {
            let mut mgr = mgr_rc.borrow_mut();
            if let Some(ref mut rec) = mgr.last_copied_capture {
                if rec.clipboard_seq == current_seq && current_seq != 0 {
                    let shift = (rec.paste_count % 6) as i32 * 24;
                    rec.paste_count = rec.paste_count.wrapping_add(1);
                    Some(PhysicalPoint::new(rec.origin.x + shift, rec.origin.y + shift))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let final_origin = match origin {
            Some(o) => o,
            None => {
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
                    let centered = m
                        .work_area
                        .center_rect(PhysicalSize::new(image.width, image.height));
                    PhysicalPoint::new(centered.left + offset, centered.top + offset)
                } else {
                    PhysicalPoint::new(120 + offset, 120 + offset)
                }
            }
        };

        Self::create_pin_at(mgr_rc, image, final_origin)
    }

    /// 恢复全部已关闭（暂存）的桌面贴图，还原其原位置、倍率、透明度、轮廓设置与标注内容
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
                Ok(handle) => {
                    mgr_rc.borrow_mut().active.insert(pin_id, handle);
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

    /// 彻底销毁全部桌面贴图（含已关闭暂存项）并立即回收像素与工作集内存
    pub fn destroy_all(&mut self) {
        let cleared_closed = self.closed_stash.len();
        self.closed_stash.clear();
        self.closed_stash.shrink_to_fit();

        let handles: Vec<PinWindowHandle> = self.active.values().copied().collect();
        for h in handles {
            h.close();
        }
        if self.active.is_empty() && cleared_closed > 0 {
            trim_process_working_set();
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

    /// 兼容退出清理入口（等同彻底销毁全部贴图）
    pub fn close_all(&mut self) {
        self.destroy_all();
    }

    pub(crate) fn on_pin_closed_to_stash(&mut self, pin_id: u64, snapshot: ClosedPinSnapshot) {
        self.active.remove(&pin_id);
        let snap_bytes = snapshot.image.compressed_bytes();
        self.closed_stash.push(snapshot);
        let evicted = evict_stash_overflow(&mut self.closed_stash, MAX_STASHED_PINS, MAX_STASHED_BYTES);
        let total_stash_kb: usize = self
            .closed_stash
            .iter()
            .map(|s| s.image.compressed_bytes())
            .sum::<usize>()
            / 1024;
        let remaining = self.active.len();
        if remaining == 0 {
            trim_process_working_set();
        }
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
        let remaining = self.active.len();
        if remaining == 0 {
            trim_process_working_set();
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
        // 按数量上限 2 淘汰最旧 2 条
        let evicted = evict_stash_overflow(&mut stash, 2, 1024 * 1024);
        assert_eq!(evicted, 2);
        assert_eq!(stash.len(), 2);

        // 按字节预算极小时，至少保留最新 1 条以防刚关掉的贴图无法恢复
        let evicted2 = evict_stash_overflow(&mut stash, 10, 1);
        assert_eq!(evicted2, 1);
        assert_eq!(stash.len(), 1);
    }
}
