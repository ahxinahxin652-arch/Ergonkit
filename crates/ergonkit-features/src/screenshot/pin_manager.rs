//! 桌面悬浮贴图管理器（PinWindowManager）
//!
//! @description 统一管理所有活跃无边框置顶贴图窗口的创建、快速截图剪贴板原位贴图记忆、
//!              鼠标穿透状态追踪、一键解除穿透与全量回收
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ergonkit_core::common::{
    ErgonResult, LogDomain, LogLevel, MonitorInfo, PhysicalPoint, PhysicalSize,
};
use ergonkit_core::screenshot::BgraImage;
use ergonkit_platform::diagnostics::{sample_resource_health, trim_process_working_set, AsyncLogger};
use ergonkit_platform::graphics::{clipboard_sequence_number, read_image_from_clipboard};
use ergonkit_platform::win32::PinWindowHandle;

use super::pin_session::spawn_pin_session_window;

/// 最近一次由本程序截图写入剪贴板的屏幕坐标快照（供紧随其后的快速贴图原位还原）
#[derive(Debug, Clone, Copy)]
struct LastCopiedCapture {
    clipboard_seq: u32,
    origin: PhysicalPoint,
    paste_count: u32,
}

/// 桌面贴图窗口全局管理器
///
/// @description 维护活跃贴图句柄表、鼠标穿透集合与最近一次截图原位记忆；当活跃贴图归零时自动修剪进程工作集并输出资源审计日志
/// @author Ahxin
/// @date 2026-12-29
pub struct PinWindowManager {
    next_id: u64,
    active: HashMap<u64, PinWindowHandle>,
    click_through_ids: HashSet<u64>,
    cascade_index: u32,
    last_copied_capture: Option<LastCopiedCapture>,
    logger: AsyncLogger,
}

impl PinWindowManager {
    pub fn new(logger: AsyncLogger) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            next_id: 1,
            active: HashMap::new(),
            click_through_ids: HashSet::new(),
            cascade_index: 0,
            last_copied_capture: None,
            logger,
        }))
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn click_through_count(&self) -> usize {
        self.click_through_ids.len()
    }

    /// 记录最近一次截图写入剪贴板时的序列号与原始屏幕坐标，供后续按贴图热键时原位贴图
    pub fn record_copied_capture(&mut self, clipboard_seq: u32, origin: PhysicalPoint) {
        self.last_copied_capture = Some(LastCopiedCapture {
            clipboard_seq,
            origin,
            paste_count: 0,
        });
    }

    /// 在指定虚拟桌面物理坐标原位创建桌面贴图（支持右键「显示工具栏」标注编辑）
    pub fn create_pin_at(
        mgr_rc: &Rc<RefCell<Self>>,
        image: BgraImage,
        origin: PhysicalPoint,
    ) -> ErgonResult<u64> {
        let (pin_id, logger) = {
            let mut mgr = mgr_rc.borrow_mut();
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.saturating_add(1);
            (id, mgr.logger.clone())
        };

        let w = image.width;
        let h = image.height;
        let handle = spawn_pin_session_window(
            pin_id,
            image,
            origin,
            Rc::downgrade(mgr_rc),
            logger,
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

    /// 一键解除全部贴图的鼠标穿透（托盘防锁死恢复入口）
    pub fn disable_all_click_through(&mut self) {
        let handles: Vec<PinWindowHandle> = self.active.values().copied().collect();
        for h in handles {
            h.set_click_through_and_notify(false);
        }
        let cleared = self.click_through_ids.len();
        self.click_through_ids.clear();
        if cleared > 0 {
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("pin_click_through_cleared count={cleared}"),
            );
        }
    }

    /// 一键关闭全部活跃贴图
    pub fn close_all(&self) {
        let handles: Vec<PinWindowHandle> = self.active.values().copied().collect();
        for h in handles {
            h.close();
        }
    }

    pub(crate) fn on_pin_click_through_changed(&mut self, pin_id: u64, click_through: bool) {
        if click_through {
            self.click_through_ids.insert(pin_id);
        } else {
            self.click_through_ids.remove(&pin_id);
        }
        self.logger.log(
            LogLevel::Info,
            LogDomain::Pin,
            &format!(
                "pin_click_through id={pin_id} enabled={click_through} total_ct={}",
                self.click_through_ids.len()
            ),
        );
    }

    pub(crate) fn on_pin_destroyed(&mut self, pin_id: u64) {
        self.active.remove(&pin_id);
        self.click_through_ids.remove(&pin_id);
        let remaining = self.active.len();
        if remaining == 0 {
            trim_process_working_set();
            let health = sample_resource_health();
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "pin_closed_all_idle last_id={pin_id} private_ws_kb={} gdi={} user={}",
                    health.private_working_set_kb, health.gdi_objects, health.user_objects
                ),
            );
        } else {
            self.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!("pin_closed id={pin_id} remaining={remaining}"),
            );
        }
    }
}
