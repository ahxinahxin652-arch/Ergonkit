//! 强类型多屏虚拟桌面坐标与 DPI 换算模型
//!
//! @description 使用有符号 i32 表达物理虚拟桌面坐标以完整支持左侧/上方副屏负坐标，并提供 PerMonitorV2 DPI 与 DIP 双向无损换算
//! @author Ahxin
//! @date 2026-12-28

use serde::{Deserialize, Serialize};

/// Windows 标准 100% 缩放基准 DPI
pub const STANDARD_DPI: u32 = 96;

/// 物理像素点（虚拟桌面坐标系，支持负坐标）
///
/// @description 以主显示器左上角为 (0, 0)，左侧或上方副屏坐标可为负值
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PhysicalPoint {
    pub x: i32,
    pub y: i32,
}

impl PhysicalPoint {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// 将物理坐标按指定 DPI 换算为逻辑 DIP 坐标
    pub fn to_dip(self, dpi: u32) -> DipPoint {
        let scale = dpi_scale(dpi);
        DipPoint {
            x: self.x as f32 / scale,
            y: self.y as f32 / scale,
        }
    }
}

/// 物理像素尺寸（非负宽高）
///
/// @description 表示窗口、选区或显示器的物理像素宽高
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhysicalSize {
    pub width: u32,
    pub height: u32,
}

impl PhysicalSize {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// 物理像素矩形（左闭右开 `[left, right) × [top, bottom)`，支持负坐标）
///
/// @description 严格遵循 Win32 RECT 约定，提供包含判定、居中定位与多屏联合包围盒计算
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhysicalRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PhysicalRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn from_origin_size(origin: PhysicalPoint, size: PhysicalSize) -> Self {
        Self {
            left: origin.x,
            top: origin.y,
            right: origin.x.saturating_add(size.width as i32),
            bottom: origin.y.saturating_add(size.height as i32),
        }
    }

    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    pub const fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub const fn contains(self, point: PhysicalPoint) -> bool {
        point.x >= self.left && point.x < self.right && point.y >= self.top && point.y < self.bottom
    }

    /// 合并两个矩形的最小外接包围盒
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    /// 计算将指定尺寸居中放入本矩形内的左上角坐标
    pub fn center_rect(self, size: PhysicalSize) -> Self {
        let w = size.width as i32;
        let h = size.height as i32;
        let x = self.left + (self.width() - w) / 2;
        let y = self.top + (self.height() - h) / 2;
        Self::new(x, y, x + w, y + h)
    }

    /// 按 DPI 换算为逻辑 DIP 矩形
    pub fn to_dip(self, dpi: u32) -> DipRect {
        let scale = dpi_scale(dpi);
        DipRect {
            left: self.left as f32 / scale,
            top: self.top as f32 / scale,
            right: self.right as f32 / scale,
            bottom: self.bottom as f32 / scale,
        }
    }
}

/// 逻辑设备无关像素点（DIP，Direct2D 绘制坐标系）
///
/// @description 1 DIP = 1/96 英寸，用于与显示缩放解耦的 UI 布局与命中测试
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DipPoint {
    pub x: f32,
    pub y: f32,
}

impl DipPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// 逻辑设备无关像素矩形（DIP）
///
/// @description 用于 ergonkit-ui 控件布局、绘制边界与鼠标命中测试
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DipRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl DipRect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    pub fn contains(self, point: DipPoint) -> bool {
        point.x >= self.left && point.x <= self.right && point.y >= self.top && point.y <= self.bottom
    }

    /// 向内收缩四边
    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self {
            left: self.left + dx,
            top: self.top + dy,
            right: (self.right - dx).max(self.left + dx),
            bottom: (self.bottom - dy).max(self.top + dy),
        }
    }
}

/// 单块物理显示器拓扑描述
///
/// @description 记录显示器虚拟桌面范围、工作区（去除任务栏）、有效 DPI 与是否为主屏
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// 显示器设备名（如 `\\.\DISPLAY1`）
    pub name: String,
    /// 全屏物理矩形（可含负坐标）
    pub bounds: PhysicalRect,
    /// 扣除任务栏后的可用工作区矩形
    pub work_area: PhysicalRect,
    /// 当前显示器有效 DPI（96 = 100%，144 = 150%，192 = 200%）
    pub dpi: u32,
    /// 是否为主显示器
    pub is_primary: bool,
}

impl MonitorInfo {
    /// 返回缩放百分比（如 100 / 125 / 150 / 200）
    pub const fn scale_percent(&self) -> u32 {
        (self.dpi * 100) / STANDARD_DPI
    }
}

/// 计算 DPI 对应的缩放系数（保护非法 0 值回退为 1.0）
pub fn dpi_scale(dpi: u32) -> f32 {
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / STANDARD_DPI as f32
    }
}

/// 将 DIP 长度换算为四舍五入的物理像素
pub fn dip_to_physical(dip: f32, dpi: u32) -> i32 {
    (dip * dpi_scale(dpi)).round() as i32
}

/// 计算多块显示器组成的全虚拟桌面包围盒
pub fn virtual_desktop_bounds(monitors: &[MonitorInfo]) -> PhysicalRect {
    monitors
        .iter()
        .fold(PhysicalRect::default(), |acc, m| acc.union(m.bounds))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn negative_secondary_monitor_virtual_bounds_are_exact() {
        let left_monitor = MonitorInfo {
            name: String::from(r"\\.\DISPLAY2"),
            bounds: PhysicalRect::new(-1920, -240, 0, 840),
            work_area: PhysicalRect::new(-1920, -240, 0, 800),
            dpi: 96,
            is_primary: false,
        };
        let primary = MonitorInfo {
            name: String::from(r"\\.\DISPLAY1"),
            bounds: PhysicalRect::new(0, 0, 2560, 1440),
            work_area: PhysicalRect::new(0, 0, 2560, 1400),
            dpi: 144,
            is_primary: true,
        };

        let bounds = virtual_desktop_bounds(&[left_monitor, primary]);
        assert_eq!(bounds, PhysicalRect::new(-1920, -240, 2560, 1440));
        assert_eq!(bounds.width(), 4480);
        assert_eq!(bounds.height(), 1680);
        assert!(bounds.contains(PhysicalPoint::new(-1920, -240)));
        assert!(!bounds.contains(PhysicalPoint::new(2560, 1440)));
    }

    #[test]
    fn dpi_and_dip_conversions_work_across_scales() {
        let p = PhysicalPoint::new(-300, 150);
        let dip = p.to_dip(144);
        assert!((dip.x - (-200.0)).abs() < 0.01);
        assert!((dip.y - 100.0).abs() < 0.01);
        assert_eq!(dip_to_physical(880.0, 144), 1320);
        assert_eq!(dip_to_physical(880.0, 0), 880);
    }

    #[test]
    fn center_rect_supports_negative_work_area() {
        let area = PhysicalRect::new(-1920, 0, 0, 1080);
        let centered = area.center_rect(PhysicalSize::new(920, 600));
        assert_eq!(centered, PhysicalRect::new(-1420, 240, -500, 840));
    }
}
