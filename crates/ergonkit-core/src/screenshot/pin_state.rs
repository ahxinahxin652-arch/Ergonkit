//! 桌面悬浮贴图变换状态机、左上角固定锚点对数缩放与阻尼动画调度器
//!
//! @description 管理单张贴图窗口的左上角固定锚点连续缩放（10%–500% + 16 MP 物理像素防爆保护）、
//!              轮廓边框开关、透明度（20%–100%）与基于 MotionConfig 的纯逻辑缩放动画及纯百分比 HUD 淡出状态机
//! @author Ahxin
//! @date 2026-12-29

use crate::common::{PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::motion::MotionConfig;

/// 最小缩放百分比（10%）
pub const PIN_MIN_SCALE_PCT: u32 = 10;
/// 最大缩放百分比（500%）
pub const PIN_MAX_SCALE_PCT: u32 = 500;
/// 最小不透明度百分比（20%，防止完全透明找不到贴图）
pub const PIN_MIN_OPACITY_PCT: u8 = 20;
/// 最大不透明度百分比（100%）
pub const PIN_MAX_OPACITY_PCT: u8 = 100;
/// 单张贴图渲染目标单边物理像素上限（防超大原图 500% 放大撑爆显存/内存）
pub const PIN_MAX_EDGE_PX: u32 = 4096;
/// 单张贴图渲染目标总像素面积上限（约 4096×4096 = 16 MP）
pub const PIN_MAX_AREA_PX: u64 = 16_777_216;
/// 单格滚轮对数几何等比缩放系数（每格 ×1.12 / ÷1.12）
pub const PIN_ZOOM_STEP_FACTOR: f64 = 1.12;
/// 缩放平滑过渡时长（毫秒，对齐 MotionConfig::DEFAULT.overlay_fade_ms）
pub const PIN_ZOOM_ANIM_DURATION_MS: u32 = MotionConfig::DEFAULT.overlay_fade_ms;
/// 停止缩放后左上角纯百分比 HUD 清晰停留时长（毫秒）
pub const PIN_HUD_HOLD_MS: u32 = 700;
/// 左上角纯百分比 HUD 淡出时长（毫秒）
pub const PIN_HUD_FADE_MS: u32 = MotionConfig::DEFAULT.overlay_fade_ms;

/// 桌面贴图窗口几何与视觉状态机（严格锁定左上角锚点，已移除鼠标穿透）
///
/// @description 严格脱离 Win32 句柄维护贴图位置、浮点缩放倍率、轮廓边框显示开关与不透明度
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinTransformState {
    pub origin: PhysicalPoint,
    pub base_size: PhysicalSize,
    scale: f64,
    pub opacity_percent: u8,
    pub show_border: bool,
}

impl PinTransformState {
    pub fn new(origin: PhysicalPoint, base_size: PhysicalSize) -> Self {
        Self {
            origin,
            base_size: PhysicalSize::new(base_size.width.max(16), base_size.height.max(16)),
            scale: 1.0,
            opacity_percent: PIN_MAX_OPACITY_PCT,
            show_border: true,
        }
    }

    /// 当前浮点缩放倍率（`1.0 == 100%`）
    pub const fn scale(self) -> f64 {
        self.scale
    }

    /// 当前四舍五入缩放百分比（如 `100`、`125`、`200`）
    pub fn scale_percent(self) -> u32 {
        (self.scale * 100.0).round().clamp(1.0, 1000.0) as u32
    }

    /// 计算当前底图在 `PIN_MAX_SCALE_PCT`、单边 `4096 px` 与总面积 `16 MP` 约束下的安全最大缩放倍率
    pub fn max_allowed_scale(self) -> f64 {
        let bw = f64::from(self.base_size.width.max(1));
        let bh = f64::from(self.base_size.height.max(1));
        let pct_cap = f64::from(PIN_MAX_SCALE_PCT) / 100.0;
        let edge_w_cap = f64::from(PIN_MAX_EDGE_PX) / bw;
        let edge_h_cap = f64::from(PIN_MAX_EDGE_PX) / bh;
        let area_cap = (PIN_MAX_AREA_PX as f64 / (bw * bh)).sqrt();
        pct_cap
            .min(edge_w_cap)
            .min(edge_h_cap)
            .min(area_cap)
            .max(1.0)
    }

    /// 计算保证窗口不小于 `24 px` 的最小合法缩放倍率
    pub fn min_allowed_scale(self) -> f64 {
        let min_dim = f64::from(self.base_size.width.min(self.base_size.height).max(1));
        let min_px_ratio = 24.0 / min_dim;
        (f64::from(PIN_MIN_SCALE_PCT) / 100.0)
            .max(min_px_ratio)
            .min(1.0)
    }

    /// 将任意缩放倍率钳位至当前贴图的安全合法区间
    pub fn clamp_scale(self, raw_scale: f64) -> f64 {
        raw_scale.clamp(self.min_allowed_scale(), self.max_allowed_scale())
    }

    /// 按滚轮步数计算下一目标对数等比缩放倍率（靠近 100% 时自动磁吸至精确 1.0）
    pub fn compute_wheel_target(self, from_scale: f64, wheel_steps: i32) -> f64 {
        if wheel_steps == 0 {
            return self.clamp_scale(from_scale);
        }
        let raw = from_scale * PIN_ZOOM_STEP_FACTOR.powi(wheel_steps);
        let mut clamped = self.clamp_scale(raw);
        if (from_scale - 1.0).abs() > 0.005 && (clamped - 1.0).abs() <= 0.035 {
            clamped = 1.0;
        }
        clamped
    }

    /// 设置当前精确缩放倍率（严格保持左上角 `origin` 不动）
    pub fn set_scale(&mut self, next_scale: f64) -> bool {
        let clamped = self.clamp_scale(next_scale);
        if (clamped - self.scale).abs() > 1e-4 {
            self.scale = clamped;
            true
        } else {
            false
        }
    }

    /// 按百分比设置精确缩放倍率（如 `33` / `50` / `100` / `200`，左上角锚点不变）
    pub fn set_scale_percent(&mut self, pct: u32) -> bool {
        self.set_scale(f64::from(pct) / 100.0)
    }

    /// 计算当前缩放后的物理窗口尺寸（严守原始宽高比）
    pub fn current_size(self) -> PhysicalSize {
        let w = (f64::from(self.base_size.width) * self.scale)
            .round()
            .max(24.0) as u32;
        let h = (f64::from(self.base_size.height) * self.scale)
            .round()
            .max(24.0) as u32;
        PhysicalSize::new(w, h)
    }

    /// 当前贴图屏幕物理矩形
    pub fn bounds(self) -> PhysicalRect {
        PhysicalRect::from_origin_size(self.origin, self.current_size())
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

/// 贴图平滑缩放动画与左上角纯百分比 HUD 帧输出
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomTickOutput {
    /// 本帧插值后的新缩放倍率（非缩放动画期为 `None`）
    pub next_scale: Option<f64>,
    /// 左上角纯百分比角标当前透明度（`0.0` 表示完全隐去）
    pub hud_alpha: f32,
    /// 是否仍需维持 16ms 轻量定时器（全部静止后返回 `false` 立即 KillTimer 归零 CPU）
    pub keep_timer: bool,
}

/// 纯逻辑贴图平滑缩放插值器与左上角比例角标生命周期控制器
///
/// @description 严格基于外部注入毫秒时间戳驱动（零系统时钟直调），支持连续滚轮无缝重定向目标倍率
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy)]
pub struct ZoomAnimator {
    animating: bool,
    start_scale: f64,
    target_scale: f64,
    anim_start_ms: u64,
    hud_visible: bool,
    hud_hold_start_ms: u64,
    last_hud_alpha: f32,
}

impl ZoomAnimator {
    pub const fn new(initial_scale: f64) -> Self {
        Self {
            animating: false,
            start_scale: initial_scale,
            target_scale: initial_scale,
            anim_start_ms: 0,
            hud_visible: false,
            hud_hold_start_ms: 0,
            last_hud_alpha: 0.0,
        }
    }

    pub const fn target_scale(&self) -> f64 {
        self.target_scale
    }

    pub const fn current_hud_alpha(&self) -> f32 {
        self.last_hud_alpha
    }

    pub const fn is_active(&self) -> bool {
        self.animating || self.hud_visible
    }

    /// 设定新目标缩放倍率并唤醒平滑过渡与左上角纯百分比 HUD
    pub fn animate_to(&mut self, current_scale: f64, target_scale: f64, now_ms: u64) {
        self.start_scale = current_scale;
        self.target_scale = target_scale;
        self.anim_start_ms = now_ms;
        self.animating = (target_scale - current_scale).abs() > 1e-4;
        self.hud_visible = true;
        self.hud_hold_start_ms = now_ms;
        self.last_hud_alpha = 1.0;
    }

    /// 立即停止所有动画与角标（用于隐藏/关闭贴图时归零定时开销）
    pub fn reset_idle(&mut self, scale: f64) {
        self.animating = false;
        self.start_scale = scale;
        self.target_scale = scale;
        self.hud_visible = false;
        self.last_hud_alpha = 0.0;
    }

    /// 推进一帧动画与 HUD 淡出，返回本帧倍率、角标透明度与是否继续保活定时器
    pub fn tick(&mut self, now_ms: u64) -> ZoomTickOutput {
        let mut next_scale = None;

        if self.animating {
            let elapsed = now_ms.saturating_sub(self.anim_start_ms).min(u64::from(u32::MAX)) as u32;
            if elapsed >= PIN_ZOOM_ANIM_DURATION_MS {
                self.animating = false;
                self.start_scale = self.target_scale;
                self.hud_hold_start_ms = now_ms;
                next_scale = Some(self.target_scale);
            } else {
                let t = f64::from(MotionConfig::progress(elapsed, PIN_ZOOM_ANIM_DURATION_MS));
                let interp = self.start_scale + (self.target_scale - self.start_scale) * t;
                next_scale = Some(interp);
            }
        }

        let hud_alpha = if self.animating {
            1.0
        } else if self.hud_visible {
            let hud_elapsed =
                now_ms.saturating_sub(self.hud_hold_start_ms).min(u64::from(u32::MAX)) as u32;
            if hud_elapsed < PIN_HUD_HOLD_MS {
                1.0
            } else if hud_elapsed < PIN_HUD_HOLD_MS + PIN_HUD_FADE_MS {
                let fade_t =
                    MotionConfig::progress(hud_elapsed - PIN_HUD_HOLD_MS, PIN_HUD_FADE_MS);
                (1.0 - fade_t).clamp(0.0, 1.0)
            } else {
                self.hud_visible = false;
                0.0
            }
        } else {
            0.0
        };

        self.last_hud_alpha = hud_alpha;
        ZoomTickOutput {
            next_scale,
            hud_alpha,
            keep_timer: self.animating || self.hud_visible,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn top_left_origin_stays_locked_and_area_cap_protects_large_images() {
        let mut small = PinTransformState::new(
            PhysicalPoint::new(120, 80),
            PhysicalSize::new(200, 100),
        );
        assert!(small.show_border);
        assert!(!small.needs_layered_alpha());

        // 小图可完整缩放至 500%，且左上角 origin 绝不漂移
        assert!(small.set_scale_percent(500));
        assert_eq!(small.origin, PhysicalPoint::new(120, 80));
        assert_eq!(small.scale_percent(), 500);
        assert_eq!(small.current_size(), PhysicalSize::new(1000, 500));

        // 4K 大图受 4096 单边与 16MP 面积天花板保护，不会无限放爆显存
        let large = PinTransformState::new(
            PhysicalPoint::new(0, 0),
            PhysicalSize::new(3840, 2160),
        );
        let max_s = large.max_allowed_scale();
        assert!((1.0..1.5).contains(&max_s));

        // 透明度低于 100% 才开启 WS_EX_LAYERED
        assert!(small.set_opacity(66));
        assert!(small.needs_layered_alpha());
        assert!(small.set_opacity(100));
        assert!(!small.needs_layered_alpha());
    }

    #[test]
    fn logarithmic_wheel_snaps_to_100_and_animator_converges_then_fades_hud() {
        let state = PinTransformState::new(
            PhysicalPoint::new(10, 10),
            PhysicalSize::new(400, 300),
        );
        // 从接近 100% 滚轮回拉时精准吸附至 1.0
        let snapped = state.compute_wheel_target(1.12, -1);
        assert!((snapped - 1.0).abs() < 1e-6);

        let mut anim = ZoomAnimator::new(1.0);
        anim.animate_to(1.0, 2.0, 1000);
        assert!(anim.is_active());

        let mid = anim.tick(1045);
        assert!(mid.next_scale.unwrap() > 1.5 && mid.next_scale.unwrap() < 2.0);
        assert_eq!(mid.hud_alpha, 1.0);
        assert!(mid.keep_timer);

        let settled = anim.tick(1100);
        assert_eq!(settled.next_scale, Some(2.0));
        assert_eq!(settled.hud_alpha, 1.0);
        assert!(settled.keep_timer);

        // 停留 700ms 后进入 90ms 淡出，结束后自动关闭定时器
        let fading = anim.tick(1100 + u64::from(PIN_HUD_HOLD_MS) + 45);
        assert!(fading.hud_alpha > 0.0 && fading.hud_alpha < 1.0);
        assert!(fading.keep_timer);

        let done = anim.tick(1100 + u64::from(PIN_HUD_HOLD_MS + PIN_HUD_FADE_MS + 10));
        assert_eq!(done.hud_alpha, 0.0);
        assert!(!done.keep_timer);
        assert!(!anim.is_active());
    }
}
