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

/// 根据逻辑图片范围、屏幕裁剪后视口与「阴影轮廓」开关计算四边外围阴影扩展像素
///
/// 仅在逻辑边与视口边重合（即真实外露的图片边界）时扩展外围阴影；放大超屏被裁切的一侧不画伪阴影。
pub fn compute_pin_shadow_insets(
    logical_rect: PhysicalRect,
    viewport_rect: PhysicalRect,
    show_shadow: bool,
) -> PinShadowInsets {
    if !show_shadow {
        return PinShadowInsets::ZERO;
    }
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
    }
}
