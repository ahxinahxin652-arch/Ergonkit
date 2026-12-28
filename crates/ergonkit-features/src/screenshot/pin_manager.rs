//! 桌面悬浮贴图管理器（PinWindowManager）
//!
//! @description 统一管理所有活跃无边框置顶贴图窗口的创建、剪贴板转贴图、鼠标穿透状态追踪、一键解除穿透与全量回收
//! @author Ahxin
//! @date 2026-12-28

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use ergonkit_core::common::{
    ErgonResult, LogDomain, LogLevel, MonitorInfo, PhysicalPoint, PhysicalSize,
};
use ergonkit_core::screenshot::BgraImage;
use ergonkit_platform::diagnostics::{sample_resource_health, trim_process_working_set, AsyncLogger};
use ergonkit_platform::graphics::read_image_from_clipboard;
use ergonkit_platform::win32::{create_pin_window, PinLifecycleListener, PinWindowHandle};

/// 桌面贴图窗口全局管理器
///
/// @description 维护活跃贴图句柄表与鼠标穿透集合；当活跃贴图归零时自动修剪进程工作集并输出资源审计日志
/// @author Ahxin
/// @date 2026-12-28
pub struct PinWindowManager {
    next_id: u64,
    active: HashMap<u64, PinWindowHandle>,
    click_through_ids: HashSet<u64>,
    cascade_index: u32,
    logger: AsyncLogger,
}

impl PinWindowManager {
    pub fn new(logger: AsyncLogger) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self {
            next_id: 1,
            active: HashMap::new(),
            click_through_ids: HashSet::new(),
            cascade_index: 0,
            logger,
        }))
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn click_through_count(&self) -> usize {
        self.click_through_ids.len()
    }

    /// 在指定虚拟桌面物理坐标原位创建桌面贴图（截图选区一键贴图时像素级严丝合缝）
    pub fn create_pin_at(
        mgr_rc: &Rc<RefCell<Self>>,
        image: BgraImage,
        origin: PhysicalPoint,
    ) -> ErgonResult<u64> {
        let pin_id = {
            let mut mgr = mgr_rc.borrow_mut();
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.saturating_add(1);
            id
        };

        let w = image.width;
        let h = image.height;
        let listener = Box::new(ManagerPinListener {
            mgr: Rc::downgrade(mgr_rc),
        });

        let handle = create_pin_window(pin_id, image, origin, listener)?;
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

    /// 从系统剪贴板读取图像并在主屏工作区居中创建桌面贴图（F3 全局热键入口）
    pub fn create_pin_from_clipboard(
        mgr_rc: &Rc<RefCell<Self>>,
        monitors: &[MonitorInfo],
    ) -> ErgonResult<u64> {
        let image = read_image_from_clipboard(None)?;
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
        let origin = if let Some(m) = primary {
            let centered = m
                .work_area
                .center_rect(PhysicalSize::new(image.width, image.height));
            PhysicalPoint::new(centered.left + offset, centered.top + offset)
        } else {
            PhysicalPoint::new(120 + offset, 120 + offset)
        };

        Self::create_pin_at(mgr_rc, image, origin)
    }

    /// 一键解除全部贴图的鼠标穿透（托盘防锁死恢复入口）
    pub fn disable_all_click_through(&mut self) {
        let handles: Vec<PinWindowHandle> = self.active.values().copied().collect();
        for h in handles {
            h.set_click_through(false);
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
}

struct ManagerPinListener {
    mgr: Weak<RefCell<PinWindowManager>>,
}

impl PinLifecycleListener for ManagerPinListener {
    fn on_click_through_changed(&mut self, pin_id: u64, click_through: bool) {
        if let Some(rc) = self.mgr.upgrade() {
            let mut mgr = rc.borrow_mut();
            if click_through {
                mgr.click_through_ids.insert(pin_id);
            } else {
                mgr.click_through_ids.remove(&pin_id);
            }
            mgr.logger.log(
                LogLevel::Info,
                LogDomain::Pin,
                &format!(
                    "pin_click_through id={pin_id} enabled={click_through} total_ct={}",
                    mgr.click_through_ids.len()
                ),
            );
        }
    }

    fn on_request_close_all(&mut self) {
        if let Some(rc) = self.mgr.upgrade() {
            rc.borrow().close_all();
        }
    }

    fn on_pin_destroyed(&mut self, pin_id: u64) {
        if let Some(rc) = self.mgr.upgrade() {
            let mut mgr = rc.borrow_mut();
            mgr.active.remove(&pin_id);
            mgr.click_through_ids.remove(&pin_id);
            let remaining = mgr.active.len();
            if remaining == 0 {
                trim_process_working_set();
                let health = sample_resource_health();
                mgr.logger.log(
                    LogLevel::Info,
                    LogDomain::Pin,
                    &format!(
                        "pin_closed_all_idle last_id={pin_id} private_ws_kb={} gdi={} user={}",
                        health.private_working_set_kb, health.gdi_objects, health.user_objects
                    ),
                );
            } else {
                mgr.logger.log(
                    LogLevel::Info,
                    LogDomain::Pin,
                    &format!("pin_closed id={pin_id} remaining={remaining}"),
                );
            }
        }
    }
}
