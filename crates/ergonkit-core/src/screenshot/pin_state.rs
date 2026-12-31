//! 桌面悬浮贴图变换状态机、固定 10% 左上角锚点缩放、多屏防出屏归位与低开销 HUD 状态机
//!
//! @description 参照 Snipaste 缩放机制：固定 ±10% 步长、10%–500% 缩放范围、严格锁定左上角锚点，
//!              并在多屏（含负坐标与异形分辨率空洞）场景下于缩小即将脱离屏幕可见区时自动将锚点重置至当前屏工作区左上角
//! @author Ahxin
//! @date 2026-12-29

use crate::common::{MonitorInfo, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::motion::MotionConfig;

/// 最小缩放百分比（10%）
pub const PIN_MIN_SCALE_PCT: u32 = 10;
/// 最大缩放百分比（500%）
pub const PIN_MAX_SCALE_PCT: u32 = 500;
/// 单格滚轮固定缩放步长（±10%）
pub const PIN_ZOOM_STEP_PCT: i32 = 10;
/// 最小不透明度百分比（20%，防止完全透明找不到贴图）
pub const PIN_MIN_OPACITY_PCT: u8 = 20;
/// 最大不透明度百分比（100%）
pub const PIN_MAX_OPACITY_PCT: u8 = 100;
/// 逻辑贴图尺寸安全单边上限（实际渲染 HWND 与 Direct2D 表面已按屏幕视口裁剪，故逻辑画布可安全支持 4K 达 500%）
pub const PIN_HW_MAX_EDGE_PX: u32 = 32_768;
/// 缩小时判定贴图即将脱离屏幕的最小可见露边阈值（物理像素）
pub const PIN_MIN_VISIBLE_PX: i32 = 32;
/// 贴图外围阴影左右扩散留白（物理像素，结合人眼边缘对比敏感度与自然悬浮感设计）
pub const PIN_SHADOW_SIDE_PX: i32 = 14;
/// 贴图外围阴影顶部扩散留白（物理像素，顶光源微下偏视觉自然）
pub const PIN_SHADOW_TOP_PX: i32 = 12;
/// 贴图外围阴影底部扩散留白（物理像素，轻微下沉强化悬浮层深）
pub const PIN_SHADOW_BOTTOM_PX: i32 = 16;

/// 方向键点按单步位移（物理像素，截图微调与贴图移动统一共享）
pub const PIN_KEY_TAP_STEP_PX: i32 = 1;
/// `Shift + 方向键` 点按快移单步位移（物理像素，贴图快移共享）
pub const PIN_KEY_SHIFT_STEP_PX: i32 = 10;
/// 方向键长按触发连续加速前的防误触死区时长（毫秒，针对精细像素微调适当放宽）
pub const PIN_KEY_HOLD_DELAY_MS: u64 = 360;
/// 方向键长按从起步速度平滑攀升至临界极速的加速时长（毫秒，平缓加速度便于精准落点）
pub const PIN_KEY_RAMP_MS: u64 = 1_100;
/// 方向键长按连续移动起步速度（物理像素/秒，柔和低速衔接 1px 点按）
pub const PIN_KEY_MIN_SPEED_PX_PER_S: f64 = 45.0;
/// 方向键长按连续移动封顶临界速度（物理像素/秒，达峰后匀速保持）
pub const PIN_KEY_MAX_SPEED_PX_PER_S: f64 = 650.0;

/// 方向键状态掩码：左
pub const PIN_DIR_LEFT: u8 = 1 << 0;
/// 方向键状态掩码：右
pub const PIN_DIR_RIGHT: u8 = 1 << 1;
/// 方向键状态掩码：上
pub const PIN_DIR_UP: u8 = 1 << 2;
/// 方向键状态掩码：下
pub const PIN_DIR_DOWN: u8 = 1 << 3;

/// 贴图窗口四边外围阴影扩展边距（仅对未遭屏幕裁切的真实图片外露边扩展，严格不侵占图片像素）
///
/// @description 将逻辑图片视口矩形与 DirectComposition 透明阴影扩展区精确解耦，离屏裁切边自动归零
/// @author Ahxin
/// @date 2026-12-30
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinShadowInsets {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PinShadowInsets {
    pub const ZERO: Self = Self {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };

    pub const fn is_zero(self) -> bool {
        self.left == 0 && self.top == 0 && self.right == 0 && self.bottom == 0
    }

    /// 将图片视口矩形按外围阴影留白外扩为完整 DirectComposition 窗口物理矩形
    pub const fn expand_rect(self, viewport: PhysicalRect) -> PhysicalRect {
        PhysicalRect::new(
            viewport.left - self.left,
            viewport.top - self.top,
            viewport.right + self.right,
            viewport.bottom + self.bottom,
        )
    }
}

/// 计算贴图固定外围画布留白（仅对未遭屏幕裁切的真实图片外露边扩展，与「轮廓开关」解耦以根治切换闪动）
///
/// @description 方案 A 核心：无论轮廓开关开启或关闭，DirectComposition 窗口与 SwapChain 始终对未裁切外露边
///              保留恒定外围透明留白，切换轮廓时零 `SetWindowPos`、零 `ResizeBuffers`、零像素位移，
///              关闭轮廓时由渲染层清空透明并配合有序 `SetWindowRgn` 实现外围跨进程鼠标穿透
/// @author Ahxin
/// @date 2026-12-31
pub fn compute_pin_canvas_insets(
    logical_rect: PhysicalRect,
    viewport_rect: PhysicalRect,
) -> PinShadowInsets {
    PinShadowInsets {
        left: if viewport_rect.left == logical_rect.left {
            PIN_SHADOW_SIDE_PX
        } else {
            0
        },
        top: if viewport_rect.top == logical_rect.top {
            PIN_SHADOW_TOP_PX
        } else {
            0
        },
        right: if viewport_rect.right == logical_rect.right {
            PIN_SHADOW_SIDE_PX
        } else {
            0
        },
        bottom: if viewport_rect.bottom == logical_rect.bottom {
            PIN_SHADOW_BOTTOM_PX
        } else {
            0
        },
    }
}

/// 根据逻辑图片范围、屏幕裁剪后视口与「阴影轮廓」开关计算四边外围阴影绘制边距
///
/// 仅在逻辑边与视口边重合（即真实外露的图片边界）且开启轮廓时返回非零边距；放大超屏被裁切的一侧不画伪阴影。
pub fn compute_pin_shadow_insets(
    logical_rect: PhysicalRect,
    viewport_rect: PhysicalRect,
    show_shadow: bool,
) -> PinShadowInsets {
    if !show_shadow {
        return PinShadowInsets::ZERO;
    }
    compute_pin_canvas_insets(logical_rect, viewport_rect)
}

/// 缩放后左上角纯百分比 HUD 清晰停留时长（毫秒）
pub const PIN_HUD_HOLD_MS: u32 = 700;
/// 左上角纯百分比 HUD 淡出时长（毫秒，对齐 MotionConfig）
pub const PIN_HUD_FADE_MS: u32 = MotionConfig::DEFAULT.overlay_fade_ms;

/// 单次缩放操作结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinZoomOutcome {
    /// 缩放百分比是否实际发生变化
    pub scale_changed: bool,
    /// 是否触发了多屏防消失保护（左上角锚点已自动归位至当前屏工作区左上角）
    pub origin_reset: bool,
}

/// 桌面贴图窗口几何与视觉状态机（严格锁定左上角锚点）
///
/// @description 严格脱离 Win32 句柄维护贴图位置、整数缩放百分比（10%–500%）、轮廓边框开关与不透明度
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinTransformState {
    pub origin: PhysicalPoint,
    pub base_size: PhysicalSize,
    scale_percent: u32,
    pub opacity_percent: u8,
    pub show_border: bool,
}

impl PinTransformState {
    pub fn new(origin: PhysicalPoint, base_size: PhysicalSize) -> Self {
        Self {
            origin,
            base_size: PhysicalSize::new(base_size.width.max(16), base_size.height.max(16)),
            scale_percent: 100,
            opacity_percent: PIN_MAX_OPACITY_PCT,
            show_border: true,
        }
    }

    /// 当前精确缩放百分比（10..=500）
    pub const fn scale_percent(self) -> u32 {
        self.scale_percent
    }

    /// 计算当前底图在 `10%–500%` 与硬件单边安全上限约束下的最大允许缩放百分比
    pub fn max_allowed_scale_percent(self) -> u32 {
        let max_dim = self.base_size.width.max(self.base_size.height).max(1);
        let hw_pct = ((u64::from(PIN_HW_MAX_EDGE_PX) * 100) / u64::from(max_dim)) as u32;
        PIN_MAX_SCALE_PCT.min(hw_pct).max(100)
    }

    /// 按滚轮步数执行固定 ±10% 左上角锚点缩放（缩小即将脱离所有屏幕时自动归位至当前屏左上角）
    pub fn step_zoom_top_left(
        &mut self,
        wheel_steps: i32,
        monitors: &[MonitorInfo],
    ) -> PinZoomOutcome {
        if wheel_steps == 0 {
            return PinZoomOutcome {
                scale_changed: false,
                origin_reset: false,
            };
        }
        let max_pct = self.max_allowed_scale_percent() as i32;
        let next_pct = (self.scale_percent as i32 + wheel_steps * PIN_ZOOM_STEP_PCT)
            .clamp(PIN_MIN_SCALE_PCT as i32, max_pct) as u32;
        self.apply_scale_top_left(next_pct, monitors)
    }

    /// 直接设定目标缩放百分比（如右键菜单 33% / 50% / 100% / 200% / 重置），同样受多屏防出屏保护
    pub fn set_scale_percent_top_left(
        &mut self,
        pct: u32,
        monitors: &[MonitorInfo],
    ) -> PinZoomOutcome {
        let clamped = pct.clamp(PIN_MIN_SCALE_PCT, self.max_allowed_scale_percent());
        self.apply_scale_top_left(clamped, monitors)
    }

    fn apply_scale_top_left(&mut self, next_pct: u32, monitors: &[MonitorInfo]) -> PinZoomOutcome {
        let old_pct = self.scale_percent;
        let old_origin = self.origin;
        let old_bounds = self.bounds();

        self.scale_percent = next_pct;
        let new_bounds = self.bounds();

        // 当图片因缩小即将脱离所有显示器的安全可见区时，立即将左上角锚点归位至缩小前所在显示器的工作区左上角
        if next_pct < old_pct && !has_safe_monitor_visibility(new_bounds, monitors) {
            if let Some(target_mon) = pick_anchor_monitor(old_bounds, monitors) {
                self.origin =
                    PhysicalPoint::new(target_mon.work_area.left, target_mon.work_area.top);
            }
        }

        PinZoomOutcome {
            scale_changed: self.scale_percent != old_pct,
            origin_reset: self.origin != old_origin,
        }
    }

    /// 计算当前缩放后的物理窗口尺寸（严守原始宽高比，最小边不低于 16 px 防止窗口坍缩）
    pub fn current_size(self) -> PhysicalSize {
        let w = ((u64::from(self.base_size.width) * u64::from(self.scale_percent) + 50) / 100)
            .max(16) as u32;
        let h = ((u64::from(self.base_size.height) * u64::from(self.scale_percent) + 50) / 100)
            .max(16) as u32;
        PhysicalSize::new(w, h)
    }

    /// 当前贴图逻辑屏幕物理矩形（完整逻辑范围，可能超出物理显示器边界）
    pub fn bounds(self) -> PhysicalRect {
        PhysicalRect::from_origin_size(self.origin, self.current_size())
    }

    /// 计算与当前在线多屏交集裁剪后的可视视口窗口矩形（严格封顶在屏幕可视面积内，彻底杜绝 500% 放大显存/内存爆炸）
    pub fn viewport_bounds(self, monitors: &[MonitorInfo]) -> PhysicalRect {
        compute_pin_viewport(self.bounds(), monitors)
    }

    /// 切换是否显示外围双层细轮廓线
    pub fn toggle_border(&mut self) -> bool {
        self.show_border = !self.show_border;
        self.show_border
    }

    /// `Ctrl + 滚轮` 调节不透明度（步进 5%，钳位 20%..=100%）
    pub fn adjust_opacity(&mut self, wheel_steps: i32) -> bool {
        let next = (i32::from(self.opacity_percent) + wheel_steps * 5)
            .clamp(i32::from(PIN_MIN_OPACITY_PCT), i32::from(PIN_MAX_OPACITY_PCT))
            as u8;
        if next != self.opacity_percent {
            self.opacity_percent = next;
            true
        } else {
            false
        }
    }

    /// 直接设定不透明度百分比（如 `33` / `66` / `100`）
    pub fn set_opacity(&mut self, pct: u8) -> bool {
        let clamped = pct.clamp(PIN_MIN_OPACITY_PCT, PIN_MAX_OPACITY_PCT);
        if clamped != self.opacity_percent {
            self.opacity_percent = clamped;
            true
        } else {
            false
        }
    }

    /// 是否需要挂载 `WS_EX_LAYERED` 分层透明样式（100% 不透明时剥离以避免 DWM 冗余重定向缓冲）
    pub const fn needs_layered_alpha(self) -> bool {
        self.opacity_percent < PIN_MAX_OPACITY_PCT
    }

    /// 换算为 Win32 SetLayeredWindowAttributes 所需的 0..=255 Alpha 字节
    pub fn layered_alpha_u8(self) -> u8 {
        ((u32::from(self.opacity_percent) * 255 + 50) / 100).clamp(51, 255) as u8
    }
}

/// 计算逻辑贴图矩形在全部在线显示器上的可视视口包围盒（常规/全屏直通零重建 + 超屏放大视口裁剪）
///
/// @description 兼顾拖动手感丝滑度与 500% 放大防显存爆炸：
///              1) 常规及 100% 全屏贴图（逻辑宽高均 ≤ 当前系统最大单屏物理尺寸）直接返回完整 `logical_rect`：
///                 Windows DWM 硬件原生支持窗口平滑移出屏边与跨异形双屏接缝，全程 0 次 `ResizeBuffers`、0 次 GPU 重绘；
///              2) 放大超单屏尺寸的巨型贴图（如 1080p 放大至 500% = 9600×5400）自动与在线显示器求交集裁剪，
///                 显存严格封顶于屏幕可视面积，杜绝 200+ MB 离屏表面分配；
///              3) 超屏大图暂时完全移出全部显示器时退回最小 16×16 占位矩形保障 Win32 HWND 有效且持续捕获拖拽消息
/// @author Ahxin
/// @date 2026-12-30
pub fn compute_pin_viewport(
    logical_rect: PhysicalRect,
    monitors: &[MonitorInfo],
) -> PhysicalRect {
    if monitors.is_empty() {
        return logical_rect;
    }

    let mut max_mon_w = 0i32;
    let mut max_mon_h = 0i32;
    for m in monitors {
        max_mon_w = max_mon_w.max(m.bounds.width());
        max_mon_h = max_mon_h.max(m.bounds.height());
    }

    // 常规尺寸及任意单屏 100% 全屏贴图不按屏幕边缘裁剪窗口大小，彻底消除拖动碰边/跨双屏时每像素 SwapChain 重建卡顿
    if logical_rect.width() <= max_mon_w && logical_rect.height() <= max_mon_h {
        return logical_rect;
    }

    let mut visible: Option<PhysicalRect> = None;
    for m in monitors {
        let ov = rect_intersection(logical_rect, m.bounds);
        if !ov.is_empty() {
            visible = Some(match visible {
                Some(acc) => acc.union(ov),
                None => ov,
            });
        }
    }

    match visible {
        Some(vp) if vp.width() >= 1 && vp.height() >= 1 => vp,
        _ => PhysicalRect::from_origin_size(
            PhysicalPoint::new(logical_rect.left, logical_rect.top),
            PhysicalSize::new(
                (logical_rect.width().clamp(1, 16)) as u32,
                (logical_rect.height().clamp(1, 16)) as u32,
            ),
        ),
    }
}

/// 两个矩形的交集（无交集时返回空矩形）
fn rect_intersection(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = a.right.min(b.right);
    let bottom = a.bottom.min(b.bottom);
    if right > left && bottom > top {
        PhysicalRect::new(left, top, right, bottom)
    } else {
        PhysicalRect::default()
    }
}

/// 判断贴图在全部在线显示器中是否至少在一块屏上保留足够可供操作的可见区域（精准兼容异形多屏空洞）
fn has_safe_monitor_visibility(rect: PhysicalRect, monitors: &[MonitorInfo]) -> bool {
    if monitors.is_empty() {
        return true;
    }
    let req_w = rect.width().clamp(1, PIN_MIN_VISIBLE_PX);
    let req_h = rect.height().clamp(1, PIN_MIN_VISIBLE_PX);
    monitors.iter().any(|m| {
        let ov = rect_intersection(rect, m.bounds);
        ov.width() >= req_w && ov.height() >= req_h
    })
}

/// 挑选贴图缩小前所在的目标显示器：优先交集面积最大者，其次中心距离最近者，最后兜底主屏
fn pick_anchor_monitor(old_bounds: PhysicalRect, monitors: &[MonitorInfo]) -> Option<&MonitorInfo> {
    if monitors.is_empty() {
        return None;
    }

    let mut best_overlap: Option<(i64, &MonitorInfo)> = None;
    for m in monitors {
        let ov = rect_intersection(old_bounds, m.bounds);
        if !ov.is_empty() {
            let area = i64::from(ov.width()) * i64::from(ov.height());
            if best_overlap.is_none_or(|(best_area, _)| area > best_area) {
                best_overlap = Some((area, m));
            }
        }
    }
    if let Some((_, mon)) = best_overlap {
        return Some(mon);
    }

    let cx = i64::from(old_bounds.left) + i64::from(old_bounds.width()) / 2;
    let cy = i64::from(old_bounds.top) + i64::from(old_bounds.height()) / 2;
    monitors
        .iter()
        .min_by_key(|m| {
            let mx = i64::from(m.bounds.left) + i64::from(m.bounds.width()) / 2;
            let my = i64::from(m.bounds.top) + i64::from(m.bounds.height()) / 2;
            (cx - mx).saturating_pow(2) + (cy - my).saturating_pow(2)
        })
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first())
}

/// 贴图方向键移动方向枚举
///
/// @description 对应桌面贴图上下左右四向键盘精细微调与长按加速移动
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinMoveDirection {
    Left,
    Right,
    Up,
    Down,
}

impl PinMoveDirection {
    #[inline]
    pub const fn mask(self) -> u8 {
        match self {
            Self::Left => PIN_DIR_LEFT,
            Self::Right => PIN_DIR_RIGHT,
            Self::Up => PIN_DIR_UP,
            Self::Down => PIN_DIR_DOWN,
        }
    }

    #[inline]
    pub const fn unit_delta(self) -> (i32, i32) {
        match self {
            Self::Left => (-1, 0),
            Self::Right => (1, 0),
            Self::Up => (0, -1),
            Self::Down => (0, 1),
        }
    }
}

/// 贴图方向键点按 1px + 长按平滑加速至临界极速纯逻辑状态机
///
/// @description 严格脱离 Win32 定时器与 `Instant::now()`，完全由调用方注入单调微秒时间戳驱动：
///              1) 首帧点按即时输出 1px（`Shift` 10px），自动屏蔽操作系统 30Hz 低刷按键重复；
///              2) 按住超过 `PIN_KEY_HOLD_DELAY_MS`（240ms）后进入二次曲线平滑加速（140 → 1600 px/s，700ms 达峰）；
///              3) 内置亚像素浮点累加器与 8 方向标量归一化，兼容 60/120/144/240Hz 帧率无关顺滑手感；
///              4) 支持反向突变归零加速与实时物理按键掩码自愈防卡键
/// @author Ahxin
/// @date 2026-12-31
#[derive(Debug, Clone, Copy, Default)]
pub struct PinKeyMoveState {
    held_mask: u8,
    hold_started_us: u64,
    last_tick_us: u64,
    acc_x: f32,
    acc_y: f32,
    last_dir: (i8, i8),
}

impl PinKeyMoveState {
    pub const fn new() -> Self {
        Self {
            held_mask: 0,
            hold_started_us: 0,
            last_tick_us: 0,
            acc_x: 0.0,
            acc_y: 0.0,
            last_dir: (0, 0),
        }
    }

    /// 是否存在任一处于按住态的方向键
    pub const fn is_active(&self) -> bool {
        self.held_mask != 0
    }

    /// 当前按住的方向键位掩码
    pub const fn held_mask(&self) -> u8 {
        self.held_mask
    }

    /// 计算当前净方向向量（互斥键如左+右自动抵消为 0）
    pub const fn net_direction(&self) -> (i8, i8) {
        let dx = if (self.held_mask & PIN_DIR_RIGHT) != 0 {
            1i8
        } else {
            0
        } - if (self.held_mask & PIN_DIR_LEFT) != 0 {
            1i8
        } else {
            0
        };
        let dy = if (self.held_mask & PIN_DIR_DOWN) != 0 {
            1i8
        } else {
            0
        } - if (self.held_mask & PIN_DIR_UP) != 0 {
            1i8
        } else {
            0
        };
        (dx, dy)
    }

    /// 处理方向键按下事件：首帧立即返回点按步进（1px / Shift 10px），系统重复键忽略交由高刷定时器推进
    pub fn on_key_down(
        &mut self,
        dir: PinMoveDirection,
        is_repeat: bool,
        shift_down: bool,
        now_us: u64,
    ) -> (i32, i32) {
        let bit = dir.mask();
        if is_repeat && (self.held_mask & bit) != 0 {
            return (0, 0);
        }

        let prev_mask = self.held_mask;
        let prev_dir = self.last_dir;
        self.held_mask |= bit;
        let next_dir = self.net_direction();

        // 首次按下或发生同轴反向急转时重置加速计时与亚像素余数；正交叠加（如 → 加 ↓）保持速度连贯
        let reversed =
            (prev_dir.0 != 0 && next_dir.0 != 0 && prev_dir.0 != next_dir.0)
                || (prev_dir.1 != 0 && next_dir.1 != 0 && prev_dir.1 != next_dir.1);
        if prev_mask == 0 || reversed {
            self.hold_started_us = now_us;
            self.last_tick_us = now_us;
            self.acc_x = 0.0;
            self.acc_y = 0.0;
        }
        self.last_dir = next_dir;

        // 仅在键首次按下（此前未处于 held_mask）时执行即时点按位移，防止重复按下重入跳步
        if (prev_mask & bit) == 0 {
            let step = if shift_down {
                PIN_KEY_SHIFT_STEP_PX
            } else {
                PIN_KEY_TAP_STEP_PX
            };
            let (ux, uy) = dir.unit_delta();
            (ux * step, uy * step)
        } else {
            (0, 0)
        }
    }

    /// 处理方向键抬起事件，返回是否仍有其它方向键保持按下
    pub fn on_key_up(&mut self, dir: PinMoveDirection, now_us: u64) -> bool {
        let bit = dir.mask();
        self.held_mask &= !bit;
        if self.held_mask == 0 {
            self.reset();
            return false;
        }
        match dir {
            PinMoveDirection::Left | PinMoveDirection::Right => self.acc_x = 0.0,
            PinMoveDirection::Up | PinMoveDirection::Down => self.acc_y = 0.0,
        }
        self.last_dir = self.net_direction();
        self.last_tick_us = now_us;
        true
    }

    /// 使用系统实时按键状态掩码同步自愈，杜绝极端情况下漏收 `WM_KEYUP` 引发卡键
    pub fn sync_held_mask(&mut self, live_mask: u8, now_us: u64) -> bool {
        let next = self.held_mask & live_mask;
        if next == self.held_mask {
            return self.is_active();
        }
        self.held_mask = next;
        if self.held_mask == 0 {
            self.reset();
            return false;
        }
        let next_dir = self.net_direction();
        if next_dir.0 == 0 {
            self.acc_x = 0.0;
        }
        if next_dir.1 == 0 {
            self.acc_y = 0.0;
        }
        self.last_dir = next_dir;
        self.last_tick_us = now_us;
        true
    }

    /// 推进一帧长按加速积分，返回本帧应提交的整数物理像素位移 `(dx, dy)`
    pub fn tick(&mut self, now_us: u64) -> (i32, i32) {
        if self.held_mask == 0 {
            return (0, 0);
        }
        let (dir_x, dir_y) = self.net_direction();
        if dir_x == 0 && dir_y == 0 {
            self.last_tick_us = now_us;
            self.acc_x = 0.0;
            self.acc_y = 0.0;
            return (0, 0);
        }

        let hold_delay_us = PIN_KEY_HOLD_DELAY_MS * 1_000;
        let elapsed_hold_us = now_us.saturating_sub(self.hold_started_us);
        if elapsed_hold_us < hold_delay_us {
            self.last_tick_us = now_us;
            return (0, 0);
        }

        let hold_end_us = self.hold_started_us.saturating_add(hold_delay_us);
        let dt_start_us = self.last_tick_us.max(hold_end_us);
        self.last_tick_us = now_us;
        if now_us <= dt_start_us {
            return (0, 0);
        }

        // 单帧 dt 钳位上限 50ms，避免系统卡顿恢复后发生瞬移
        let dt_us = (now_us - dt_start_us).min(50_000);
        let ramp_elapsed_us = elapsed_hold_us - hold_delay_us;
        let speed = Self::speed_at_ramp_us(ramp_elapsed_us);
        let diag_scale = if dir_x != 0 && dir_y != 0 {
            std::f64::consts::FRAC_1_SQRT_2
        } else {
            1.0
        };
        let dist = (speed * (dt_us as f64 / 1_000_000.0) * diag_scale) as f32;

        self.acc_x += f32::from(dir_x) * dist;
        self.acc_y += f32::from(dir_y) * dist;

        let step_x = self.acc_x.trunc() as i32;
        let step_y = self.acc_y.trunc() as i32;
        self.acc_x -= step_x as f32;
        self.acc_y -= step_y as f32;
        (step_x, step_y)
    }

    /// 计算长按进入加速阶段 `ramp_elapsed_us` 微秒后的瞬时速度（像素/秒）
    pub fn speed_at_ramp_us(ramp_elapsed_us: u64) -> f64 {
        let ramp_total_us = (PIN_KEY_RAMP_MS * 1_000) as f64;
        let u = ((ramp_elapsed_us as f64) / ramp_total_us).clamp(0.0, 1.0);
        PIN_KEY_MIN_SPEED_PX_PER_S
            + (PIN_KEY_MAX_SPEED_PX_PER_S - PIN_KEY_MIN_SPEED_PX_PER_S) * u * u
    }

    /// 计算下一次建议定时唤醒间隔（毫秒）：死区阶段仅 1 次唤醒（点按零浪费），加速/巡航期按屏幕帧间隔运行
    pub fn suggested_timer_ms(&self, now_us: u64, frame_ms: u32) -> Option<u32> {
        if self.held_mask == 0 {
            return None;
        }
        let step_ms = frame_ms.clamp(4, 16);
        let hold_delay_us = PIN_KEY_HOLD_DELAY_MS * 1_000;
        let elapsed_hold_us = now_us.saturating_sub(self.hold_started_us);
        if elapsed_hold_us < hold_delay_us {
            let rem_ms = ((hold_delay_us - elapsed_hold_us).div_ceil(1_000)) as u32;
            Some(rem_ms.max(step_ms))
        } else {
            Some(step_ms)
        }
    }

    /// 当某轴撞到屏幕边缘被钳位阻断时清空该轴亚像素余数，避免反向回拉产生粘滞感
    pub fn clear_blocked_axis(&mut self, blocked_x: bool, blocked_y: bool) {
        if blocked_x {
            self.acc_x = 0.0;
        }
        if blocked_y {
            self.acc_y = 0.0;
        }
    }

    /// 彻底清零按键移动状态（失焦/拖拽/菜单/退出时立即调用）
    pub fn reset(&mut self) {
        self.held_mask = 0;
        self.hold_started_us = 0;
        self.last_tick_us = 0;
        self.acc_x = 0.0;
        self.acc_y = 0.0;
        self.last_dir = (0, 0);
    }
}

/// 将贴图方向键位移 `(dx, dy)` 严格钳位至多显示屏物理并集内（0px 严丝合缝贴边 + 斜向贴墙滑动）
///
/// @description 基于 Windows 多显示器矩形两两互不相交的几何充要条件：
///              1) 常规屏内贴图：要求移动后被全部在线显示器覆盖的总面积严格等于贴图自身面积——天然支持
///                 负坐标副屏、无缝跨屏接缝移动，同时精准拦截异形 L 型/错位多屏空洞边缘；
///              2) 鼠标预拖出屏外或 500% 放大超屏贴图：要求移动后覆盖面积不低于移动前（只许往屏内拉或
///                 在超屏有效画幅内平移，严禁继续推离屏幕边缘）；
///              3) X/Y 分轴独立推进 + 整数二分求最大合法步长，高速长按撞边时精确 0px 贴齐屏边且斜向可沿边滑行
/// @author Ahxin
/// @date 2026-12-31
pub fn clamp_pin_move_to_monitors(
    logical_rect: PhysicalRect,
    dx: i32,
    dy: i32,
    monitors: &[MonitorInfo],
) -> (i32, i32) {
    if monitors.is_empty() || (dx == 0 && dy == 0) {
        return (dx, dy);
    }
    let applied_x = clamp_single_axis_pin_step(logical_rect, true, dx, monitors);
    let after_x = translate_rect(logical_rect, applied_x, 0);
    let applied_y = clamp_single_axis_pin_step(after_x, false, dy, monitors);
    (applied_x, applied_y)
}

#[inline]
fn translate_rect(rect: PhysicalRect, dx: i32, dy: i32) -> PhysicalRect {
    PhysicalRect::new(
        rect.left.saturating_add(dx),
        rect.top.saturating_add(dy),
        rect.right.saturating_add(dx),
        rect.bottom.saturating_add(dy),
    )
}

fn covered_area_on_monitors(rect: PhysicalRect, monitors: &[MonitorInfo]) -> i64 {
    let mut total = 0i64;
    for m in monitors {
        let ov = rect_intersection(rect, m.bounds);
        if !ov.is_empty() {
            total += i64::from(ov.width()) * i64::from(ov.height());
        }
    }
    total
}

fn nearest_monitor_center_dist_sq(rect: PhysicalRect, monitors: &[MonitorInfo]) -> i128 {
    let cx = i128::from(rect.left) + i128::from(rect.width()) / 2;
    let cy = i128::from(rect.top) + i128::from(rect.height()) / 2;
    monitors
        .iter()
        .map(|m| {
            let mx = i128::from(m.bounds.left) + i128::from(m.bounds.width()) / 2;
            let my = i128::from(m.bounds.top) + i128::from(m.bounds.height()) / 2;
            let dx = cx - mx;
            let dy = cy - my;
            dx * dx + dy * dy
        })
        .min()
        .unwrap_or(i128::MAX)
}

fn clamp_single_axis_pin_step(
    rect: PhysicalRect,
    axis_x: bool,
    delta: i32,
    monitors: &[MonitorInfo],
) -> i32 {
    if delta == 0 {
        return 0;
    }
    let sign = delta.signum();
    let mag = delta.unsigned_abs().min(i32::MAX as u32) as i32;
    let base_cov = covered_area_on_monitors(rect, monitors);
    let base_dist = if base_cov == 0 {
        nearest_monitor_center_dist_sq(rect, monitors)
    } else {
        0
    };

    let is_valid = |step_mag: i32| -> bool {
        let shift = sign.saturating_mul(step_mag);
        let shifted = if axis_x {
            translate_rect(rect, shift, 0)
        } else {
            translate_rect(rect, 0, shift)
        };
        let cov = covered_area_on_monitors(shifted, monitors);
        if base_cov > 0 {
            cov >= base_cov
        } else {
            cov > 0 || nearest_monitor_center_dist_sq(shifted, monitors) < base_dist
        }
    };

    if is_valid(mag) {
        return delta;
    }

    let mut lo = 0i32;
    let mut hi = mag;
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if is_valid(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    sign.saturating_mul(lo)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HudPhase {
    Hidden,
    Holding { started_ms: u64 },
    Fading { started_ms: u64 },
}

/// 左上角纯百分比 HUD 推进输出
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudTickOutput {
    /// 当前角标不透明度（`0.0` 表示完全隐藏）
    pub alpha: f32,
    /// 下一次建议定时唤醒间隔（毫秒）；`None` 表示立即 `KillTimer` 归零 CPU
    pub next_timer_ms: Option<u32>,
}

/// 超低唤醒次数的左上角纯百分比缩放角标状态机
///
/// @description 停留阶段（700ms）仅需 1 次单发定时唤醒，仅在最后 90ms 淡出期间使用 16ms 刷新，
///              淡出完毕立即返回 `None` 关闭定时器确保空载 0% CPU
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy)]
pub struct ZoomHudState {
    phase: HudPhase,
    alpha: f32,
}

impl Default for ZoomHudState {
    fn default() -> Self {
        Self::new()
    }
}

impl ZoomHudState {
    pub const fn new() -> Self {
        Self {
            phase: HudPhase::Hidden,
            alpha: 0.0,
        }
    }

    pub const fn alpha(&self) -> f32 {
        self.alpha
    }

    /// 触发或续期显示左上角百分比 HUD，返回首次建议定时唤醒间隔（`PIN_HUD_HOLD_MS`）
    pub fn trigger(&mut self, now_ms: u64) -> u32 {
        self.phase = HudPhase::Holding { started_ms: now_ms };
        self.alpha = 1.0;
        PIN_HUD_HOLD_MS
    }

    /// 立即隐藏角标（关闭/销毁贴图时归零状态）
    pub fn hide(&mut self) {
        self.phase = HudPhase::Hidden;
        self.alpha = 0.0;
    }

    /// 推进角标状态，返回最新透明度与下一次定时器间隔（`None` 时应 `KillTimer`）
    pub fn tick(&mut self, now_ms: u64) -> HudTickOutput {
        match self.phase {
            HudPhase::Hidden => {
                self.alpha = 0.0;
                HudTickOutput {
                    alpha: 0.0,
                    next_timer_ms: None,
                }
            }
            HudPhase::Holding { started_ms } => {
                let elapsed =
                    now_ms.saturating_sub(started_ms).min(u64::from(u32::MAX)) as u32;
                if elapsed >= PIN_HUD_HOLD_MS {
                    let over = elapsed.saturating_sub(PIN_HUD_HOLD_MS);
                    if over >= PIN_HUD_FADE_MS {
                        self.phase = HudPhase::Hidden;
                        self.alpha = 0.0;
                        HudTickOutput {
                            alpha: 0.0,
                            next_timer_ms: None,
                        }
                    } else {
                        self.phase = HudPhase::Fading {
                            started_ms: now_ms.saturating_sub(u64::from(over)),
                        };
                        let t = MotionConfig::progress(over, PIN_HUD_FADE_MS);
                        self.alpha = (1.0 - t).clamp(0.0, 1.0);
                        HudTickOutput {
                            alpha: self.alpha,
                            next_timer_ms: Some(16),
                        }
                    }
                } else {
                    self.alpha = 1.0;
                    HudTickOutput {
                        alpha: 1.0,
                        next_timer_ms: Some((PIN_HUD_HOLD_MS - elapsed).max(16)),
                    }
                }
            }
            HudPhase::Fading { started_ms } => {
                let elapsed =
                    now_ms.saturating_sub(started_ms).min(u64::from(u32::MAX)) as u32;
                if elapsed >= PIN_HUD_FADE_MS {
                    self.phase = HudPhase::Hidden;
                    self.alpha = 0.0;
                    HudTickOutput {
                        alpha: 0.0,
                        next_timer_ms: None,
                    }
                } else {
                    let t = MotionConfig::progress(elapsed, PIN_HUD_FADE_MS);
                    self.alpha = (1.0 - t).clamp(0.0, 1.0);
                    HudTickOutput {
                        alpha: self.alpha,
                        next_timer_ms: Some(16),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn dual_monitors() -> Vec<MonitorInfo> {
        vec![
            MonitorInfo {
                name: String::from(r"\\.\DISPLAY2"),
                bounds: PhysicalRect::new(-1920, 0, 0, 1080),
                work_area: PhysicalRect::new(-1920, 40, 0, 1080),
                dpi: 96,
                is_primary: false,
            },
            MonitorInfo {
                name: String::from(r"\\.\DISPLAY1"),
                bounds: PhysicalRect::new(0, 0, 1920, 1080),
                work_area: PhysicalRect::new(0, 0, 1920, 1040),
                dpi: 144,
                is_primary: true,
            },
        ]
    }

    #[test]
    fn fixed_10_percent_step_and_10_to_500_bounds_work() {
        let mons = dual_monitors();
        let mut pin = PinTransformState::new(
            PhysicalPoint::new(200, 120),
            PhysicalSize::new(1920, 1080),
        );
        // 1920x1080 支持完整 10%–500% 范围，且每次滚轮精确增减 10%
        assert_eq!(pin.max_allowed_scale_percent(), 500);

        let up = pin.step_zoom_top_left(1, &mons);
        assert!(up.scale_changed && !up.origin_reset);
        assert_eq!(pin.scale_percent(), 110);
        assert_eq!(pin.origin, PhysicalPoint::new(200, 120));

        let down = pin.step_zoom_top_left(-1, &mons);
        assert!(down.scale_changed);
        assert_eq!(pin.scale_percent(), 100);

        // 极限边界严格钳位在 10%..=500%
        pin.step_zoom_top_left(100, &mons);
        assert_eq!(pin.scale_percent(), 500);
        pin.step_zoom_top_left(-100, &mons);
        assert_eq!(pin.scale_percent(), 10);
    }

    #[test]
    fn shrinking_off_secondary_left_edge_resets_to_that_monitor_work_area_top_left() {
        let mons = dual_monitors();
        // 贴图大部分在左副屏 DISPLAY2 (-1920..0) 左侧外部，仅右侧露出 60px (x = -1920..-1860)
        let mut pin = PinTransformState::new(
            PhysicalPoint::new(-2460, 200),
            PhysicalSize::new(600, 400),
        );
        // 缩小 10% → 宽变 540 → 右边缘退到 -1920，彻底脱离屏幕！应立刻归位到 DISPLAY2 工作区左上角 (-1920, 40)
        let res = pin.step_zoom_top_left(-1, &mons);
        assert!(res.scale_changed);
        assert!(res.origin_reset);
        assert_eq!(pin.scale_percent(), 90);
        assert_eq!(pin.origin, PhysicalPoint::new(-1920, 40));
    }

    #[test]
    fn shrinking_across_monitor_seam_does_not_false_reset_when_visible_on_left_monitor() {
        let mons = dual_monitors();
        // 贴图横跨 DISPLAY2 与 DISPLAY1 接缝：x = -300..+300
        let mut pin = PinTransformState::new(
            PhysicalPoint::new(-300, 200),
            PhysicalSize::new(600, 400),
        );
        // 缩小至 50% (x = -300..0)：虽然离开主屏，但在左副屏 DISPLAY2 完全可见，绝不误重置
        let res = pin.set_scale_percent_top_left(50, &mons);
        assert!(res.scale_changed);
        assert!(!res.origin_reset);
        assert_eq!(pin.origin, PhysicalPoint::new(-300, 200));
    }

    #[test]
    fn shrinking_into_asymmetric_multi_monitor_dead_zone_resets_to_primary() {
        // 副屏矮且靠下 (-1920, 360..1440)，主屏高 (0, 0..1440)：(-1920..0, 0..360) 为虚拟桌面空洞
        let asym = vec![
            MonitorInfo {
                name: String::from(r"\\.\DISPLAY2"),
                bounds: PhysicalRect::new(-1920, 360, 0, 1440),
                work_area: PhysicalRect::new(-1920, 360, 0, 1400),
                dpi: 96,
                is_primary: false,
            },
            MonitorInfo {
                name: String::from(r"\\.\DISPLAY1"),
                bounds: PhysicalRect::new(0, 0, 2560, 1440),
                work_area: PhysicalRect::new(0, 0, 2560, 1400),
                dpi: 144,
                is_primary: true,
            },
        ];
        // 贴图左上角位于虚拟空洞 (-540, 40)，仅右侧 60px 露出在主屏 (0..60)
        let mut pin = PinTransformState::new(
            PhysicalPoint::new(-540, 40),
            PhysicalSize::new(600, 200),
        );
        // 缩小 10% 后宽 540 → 右边缘为 0，完全落入空洞！应立即归位到主屏左上角 (0, 0)
        let res = pin.step_zoom_top_left(-1, &asym);
        assert!(res.origin_reset);
        assert_eq!(pin.origin, PhysicalPoint::new(0, 0));
    }

    #[test]
    fn zoom_hud_uses_single_hold_wakeup_then_fades_and_stops_timer() {
        let mut hud = ZoomHudState::new();
        assert_eq!(hud.trigger(1000), PIN_HUD_HOLD_MS);
        assert_eq!(hud.alpha(), 1.0);

        let mid_hold = hud.tick(1300);
        assert_eq!(mid_hold.alpha, 1.0);
        assert_eq!(mid_hold.next_timer_ms, Some(400));

        let start_fade = hud.tick(1700);
        assert_eq!(start_fade.next_timer_ms, Some(16));

        let mid_fade = hud.tick(1745);
        assert!(mid_fade.alpha > 0.0 && mid_fade.alpha < 1.0);
        assert_eq!(mid_fade.next_timer_ms, Some(16));

        let done = hud.tick(1800);
        assert_eq!(done.alpha, 0.0);
        assert_eq!(done.next_timer_ms, None);
    }

    #[test]
    fn viewport_clamps_500_percent_fullscreen_to_single_monitor_and_supports_dual_seam() {
        let mons = dual_monitors();
        // 1920×1080 全屏图放大至 500% -> 逻辑尺寸 9600×5400，但视口严格裁剪在主屏 1920×1080（零离屏 207MB 分配）
        let mut pin = PinTransformState::new(PhysicalPoint::new(0, 0), PhysicalSize::new(1920, 1080));
        pin.set_scale_percent_top_left(500, &mons);
        assert_eq!(pin.bounds(), PhysicalRect::new(0, 0, 9600, 5400));
        assert_eq!(pin.viewport_bounds(&mons), PhysicalRect::new(0, 0, 1920, 1080));

        // 向左拖过双屏接缝（x = -500）时视口平滑延展覆盖双屏可见区（2420×1080），绝不越过右屏边界
        pin.origin = PhysicalPoint::new(-500, -200);
        assert_eq!(pin.viewport_bounds(&mons), PhysicalRect::new(-500, 0, 1920, 1080));

        // 普通小图完全在屏内时视口等于逻辑矩形
        let small = PinTransformState::new(PhysicalPoint::new(100, 100), PhysicalSize::new(400, 300));
        assert_eq!(small.viewport_bounds(&mons), small.bounds());

        // 100% 全屏贴图拖出屏幕边缘或跨异形双屏接缝时保持恒定完整尺寸，绝不缩减视口触发拖动期 SwapChain 重建
        let mut fullscreen_100 =
            PinTransformState::new(PhysicalPoint::new(1, 1), PhysicalSize::new(1920, 1080));
        assert_eq!(
            fullscreen_100.viewport_bounds(&mons),
            PhysicalRect::new(1, 1, 1921, 1081)
        );
        fullscreen_100.origin = PhysicalPoint::new(-800, 120);
        assert_eq!(
            fullscreen_100.viewport_bounds(&mons),
            PhysicalRect::new(-800, 120, 1120, 1200)
        );

        // 超大贴图拖拽完全移出全部显示器时退回合法非空最小占位矩形，绝不触发 0x0 窗口异常
        let offscreen = PhysicalRect::new(5000, 5000, 9000, 8000);
        let fb = compute_pin_viewport(offscreen, &mons);
        assert_eq!(fb.width(), 16);
        assert_eq!(fb.height(), 16);
    }

    #[test]
    fn shadow_insets_only_expand_unclipped_edges_and_respect_toggle() {
        let logical = PhysicalRect::new(100, 100, 500, 400);
        // 完整屏内小图：四边均为真实外露边，扩展完整外围阴影
        let full = compute_pin_shadow_insets(logical, logical, true);
        assert_eq!(
            full,
            PinShadowInsets {
                left: PIN_SHADOW_SIDE_PX,
                top: PIN_SHADOW_TOP_PX,
                right: PIN_SHADOW_SIDE_PX,
                bottom: PIN_SHADOW_BOTTOM_PX,
            }
        );
        assert_eq!(
            full.expand_rect(logical),
            PhysicalRect::new(
                100 - PIN_SHADOW_SIDE_PX,
                100 - PIN_SHADOW_TOP_PX,
                500 + PIN_SHADOW_SIDE_PX,
                400 + PIN_SHADOW_BOTTOM_PX
            )
        );

        // 关闭轮廓阴影时严格归零
        assert_eq!(
            compute_pin_shadow_insets(logical, logical, false),
            PinShadowInsets::ZERO
        );

        // 500% 放大超屏（右/下边被屏边裁切）：仅左/上真实外露边扩展阴影，裁切边严格归零
        let zoomed_logical = PhysicalRect::new(0, 0, 9600, 5400);
        let clipped_vp = PhysicalRect::new(0, 0, 1920, 1080);
        let partial = compute_pin_shadow_insets(zoomed_logical, clipped_vp, true);
        assert_eq!(
            partial,
            PinShadowInsets {
                left: PIN_SHADOW_SIDE_PX,
                top: PIN_SHADOW_TOP_PX,
                right: 0,
                bottom: 0,
            }
        );

        // 方案 A 固定外围画布边距不受轮廓开关影响，与外露边完全对齐
        assert_eq!(compute_pin_canvas_insets(logical, logical), full);
        assert_eq!(compute_pin_canvas_insets(zoomed_logical, clipped_vp), partial);
    }

    #[test]
    fn key_move_state_taps_1px_ignores_os_repeat_and_accelerates_to_cap() {
        let mut st = PinKeyMoveState::new();
        assert!(!st.is_active());
        assert_eq!(st.suggested_timer_ms(0, 8), None);

        // 1. 首帧点按即时移动 1px，系统自动重复忽略
        assert_eq!(st.on_key_down(PinMoveDirection::Right, false, false, 0), (1, 0));
        assert_eq!(st.on_key_down(PinMoveDirection::Right, true, false, 33_000), (0, 0));
        assert_eq!(st.suggested_timer_ms(0, 8), Some(PIN_KEY_HOLD_DELAY_MS as u32));

        // 2. 死区（< 360ms）内不产生连续位移
        assert_eq!(st.tick(180_000), (0, 0));
        assert_eq!(st.tick(359_000), (0, 0));

        // 3. 超过 360ms 进入平缓加速阶段：起步极其克制，达峰（360+1100=1460ms）后保持 650 px/s 临界极速匀速
        assert_eq!(st.tick(360_000), (0, 0));
        let mut early_sum = 0;
        let mut t = 360_000u64;
        for _ in 0..10 {
            t += 16_000;
            early_sum += st.tick(t).0;
        }
        // 前 160ms 起步阶段总位移应极其柔和（约 7–9px）
        assert!((5..=14).contains(&early_sum), "early_sum={early_sum}");

        // 推进到 1600ms（已达 650 px/s 极速平台期），再跑 10 个 16ms 帧应精确恒定约 104px
        let _ = st.tick(1_550_000);
        let _ = st.tick(1_600_000);
        let mut cruise_a = 0;
        let mut ct = 1_600_000u64;
        for _ in 0..10 {
            ct += 16_000;
            cruise_a += st.tick(ct).0;
        }
        let mut cruise_b = 0;
        for _ in 0..10 {
            ct += 16_000;
            cruise_b += st.tick(ct).0;
        }
        assert!(
            (102..=106).contains(&cruise_a) && (102..=106).contains(&cruise_b),
            "cruise_a={cruise_a}, cruise_b={cruise_b}"
        );
        assert!(cruise_a > early_sum * 5);

        // 4. 松键立即停止且定时器归零
        assert!(!st.on_key_up(PinMoveDirection::Right, ct + 10_000));
        assert!(!st.is_active());
        assert_eq!(st.suggested_timer_ms(ct + 10_000, 8), None);

        // 5. Shift + 点按即时步进 10px
        assert_eq!(st.on_key_down(PinMoveDirection::Up, false, true, 2_000_000), (0, -10));
        assert!(st.sync_held_mask(PIN_DIR_UP, 2_010_000));
        // 物理键掩码归零自动自愈防卡键
        assert!(!st.sync_held_mask(0, 2_020_000));
        assert!(!st.is_active());
    }

    #[test]
    fn clamp_pin_move_stops_flush_at_edges_supports_multimonitor_seam_and_blocks_dead_zone() {
        let mons = dual_monitors();

        // 1. 主屏右边界（1920）：距边缘仅 5px 时输入 25px 步长，精确 0px 贴边停止
        let near_right = PhysicalRect::new(1515, 200, 1915, 500);
        assert_eq!(clamp_pin_move_to_monitors(near_right, 25, 0, &mons), (5, 0));
        let flush_right = PhysicalRect::new(1520, 200, 1920, 500);
        assert_eq!(clamp_pin_move_to_monitors(flush_right, 1, 0, &mons), (0, 0));

        // 2. 斜向撞右边界时 X 轴停止，Y 轴继续贴墙顺滑下滑
        assert_eq!(clamp_pin_move_to_monitors(near_right, 25, 12, &mons), (5, 12));

        // 3. 跨双屏接缝（主屏 0..1920 向左进入负坐标副屏 -1920..0）完全放行，直至副屏最左端 -1920 停止
        let at_seam = PhysicalRect::new(10, 200, 410, 500);
        assert_eq!(clamp_pin_move_to_monitors(at_seam, -30, 0, &mons), (-30, 0));
        let near_far_left = PhysicalRect::new(-1916, 200, -1516, 500);
        assert_eq!(clamp_pin_move_to_monitors(near_far_left, -20, 0, &mons), (-4, 0));

        // 4. 异形 L 型多屏空洞（左副屏矮 -1920..0, 360..1440；主屏高 0..2560, 0..1440）
        // 在主屏左上空洞对应高度 y=40..240 向左移动，必须严格停在 x=0 绝不进入 (-1920..0, 0..360) 空洞
        let asym = vec![
            MonitorInfo {
                name: String::from(r"\\.\DISPLAY2"),
                bounds: PhysicalRect::new(-1920, 360, 0, 1440),
                work_area: PhysicalRect::new(-1920, 360, 0, 1400),
                dpi: 96,
                is_primary: false,
            },
            MonitorInfo {
                name: String::from(r"\\.\DISPLAY1"),
                bounds: PhysicalRect::new(0, 0, 2560, 1440),
                work_area: PhysicalRect::new(0, 0, 2560, 1400),
                dpi: 144,
                is_primary: true,
            },
        ];
        let near_cliff = PhysicalRect::new(6, 40, 406, 240);
        assert_eq!(clamp_pin_move_to_monitors(near_cliff, -20, 0, &asym), (-6, 0));
        // 但在下方共有高度 y=500..700 则可顺利跨过 x=0 进入左副屏
        let below_cliff = PhysicalRect::new(6, 500, 406, 700);
        assert_eq!(clamp_pin_move_to_monitors(below_cliff, -20, 0, &asym), (-20, 0));

        // 5. 已被鼠标拖出一半到屏外时：禁止继续往屏外推，允许往屏内拉回
        let half_out = PhysicalRect::new(1720, 200, 2120, 500);
        assert_eq!(clamp_pin_move_to_monitors(half_out, 10, 0, &mons), (0, 0));
        assert_eq!(clamp_pin_move_to_monitors(half_out, -10, 0, &mons), (-10, 0));

        // 6. 500% 放大超屏贴图（9600x5400 在双屏 -1920..1920, 0..1080）：允许在有效画幅内平移，撞边禁止露空
        let single_mon = vec![mons[1].clone()];
        let zoomed_at_origin = PhysicalRect::new(0, 0, 9600, 5400);
        assert_eq!(clamp_pin_move_to_monitors(zoomed_at_origin, 10, 0, &single_mon), (0, 0));
        assert_eq!(clamp_pin_move_to_monitors(zoomed_at_origin, -30, -20, &single_mon), (-30, -20));
        let zoomed_near_end = PhysicalRect::new(-7675, 0, 1925, 5400);
        assert_eq!(clamp_pin_move_to_monitors(zoomed_near_end, -20, 0, &single_mon), (-5, 0));
    }
}
