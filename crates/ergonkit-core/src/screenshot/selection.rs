//! 截图选区状态机、窗口智能吸附、8 控制柄缩放与浮层防出屏布局
//!
//! @description 纯逻辑管理「悬停窗口自动吸附 → 拖拽新建框选 → 8 控制柄缩放/平移/1px 键盘微调」完整选区生命周期，
//!              并提供跨屏混合 DPI 安全的工具栏与放大镜避让翻转算法
//! @author Ahxin
//! @date 2026-12-28

use crate::common::{PhysicalPoint, PhysicalRect, PhysicalSize};
use super::image_buffer::BgraImage;

/// 顶层窗口 Z-Order 智能吸附节点（严格按从前到后遮挡顺序排列）
///
/// @description 记录每个可见顶层窗口的真实视觉边框、自定义阴影分层标志与严格裁剪于窗体内的子控件列表，
///              供 `SelectionModel` 执行前景优先遮挡判定与精准贴边吸附
/// @author Ahxin
/// @date 2026-12-30
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSnapNode {
    pub hwnd: isize,
    pub frame_rect: PhysicalRect,
    /// 是否为 `WS_EX_LAYERED` 且 DWM 边界与窗口外框一致的自定义阴影窗（如微信/QQ/Qt/Electron 无边框窗）
    pub is_layered_custom_shadow: bool,
    /// 已裁剪在 `frame_rect` 内部的可见子窗口/客户区候选矩形
    pub children: Vec<PhysicalRect>,
}

/// 选区边框 8 方向缩放控制柄
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

/// 选区鼠标命中区域分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionHit {
    Outside,
    InsideBody,
    Handle(ResizeHandle),
}

/// 选区主阶段状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionPhase {
    /// 尚未锁定选区，实时高亮光标下最小窗口/UI 控件候选框
    HoveringCandidate,
    /// 正在按住鼠标左键拉出新选区
    DraggingNew { anchor: PhysicalPoint },
    /// 选区已锁定（可平移、缩放或直接绘制标注）
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveAdjustment {
    Move {
        start_cursor: PhysicalPoint,
        initial_rect: PhysicalRect,
    },
    Resize {
        handle: ResizeHandle,
        initial_rect: PhysicalRect,
    },
}

/// 截图选区状态机
///
/// @description 完整支持负坐标虚拟桌面边界钳位、最小面积优先的窗口/子控件吸附与 1px 键盘微调
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone)]
pub struct SelectionModel {
    virtual_bounds: PhysicalRect,
    phase: SelectionPhase,
    hovered_candidate: Option<PhysicalRect>,
    selection: Option<PhysicalRect>,
    adjustment: Option<ActiveAdjustment>,
}

impl SelectionModel {
    pub fn new(virtual_bounds: PhysicalRect) -> Self {
        Self {
            virtual_bounds,
            phase: SelectionPhase::HoveringCandidate,
            hovered_candidate: None,
            selection: None,
            adjustment: None,
        }
    }

    pub const fn virtual_bounds(&self) -> PhysicalRect {
        self.virtual_bounds
    }

    pub const fn phase(&self) -> SelectionPhase {
        self.phase
    }

    pub const fn locked_selection(&self) -> Option<PhysicalRect> {
        self.selection
    }

    /// 判断当前是否正在拖拽选区控制柄或四边执行尺寸缩放（供遮罩按需联动像素放大镜）
    pub const fn is_resizing(&self) -> bool {
        matches!(self.adjustment, Some(ActiveAdjustment::Resize { .. }))
    }

    /// 框选拖拽新选区期间按住 `Space` 平移整个选区（同步平移起点锚点，保持宽高与多屏边界钳位）
    pub fn pan_dragging_new(&mut self, dx: i32, dy: i32, prev_cursor: PhysicalPoint) -> bool {
        let SelectionPhase::DraggingNew { anchor } = self.phase else {
            return false;
        };
        let cur_rect = self
            .selection
            .unwrap_or_else(|| normalize_rect(anchor, clamp_point(prev_cursor, self.virtual_bounds)));
        let translated = translate_clamped(cur_rect, dx, dy, self.virtual_bounds);
        let actual_dx = translated.left - cur_rect.left;
        let actual_dy = translated.top - cur_rect.top;
        if actual_dx == 0 && actual_dy == 0 {
            return false;
        }
        let next_anchor = clamp_point(
            PhysicalPoint::new(anchor.x + actual_dx, anchor.y + actual_dy),
            self.virtual_bounds,
        );
        self.phase = SelectionPhase::DraggingNew {
            anchor: next_anchor,
        };
        if translated.width() >= 2 && translated.height() >= 2 {
            self.selection = Some(translated);
        }
        true
    }

    /// 获取当前应当高亮展示的选区矩形（锁定选区优先，其次为悬停吸附候选框）
    pub fn active_rect(&self) -> Option<PhysicalRect> {
        self.selection.or(self.hovered_candidate)
    }

    /// 在悬停态下更新光标位置并从候选窗口/控件列表中挑选面积最小的包含矩形
    pub fn update_hover(&mut self, candidates: &[PhysicalRect], cursor: PhysicalPoint) {
        if self.phase == SelectionPhase::HoveringCandidate {
            self.hovered_candidate =
                pick_smallest_containing_rect(candidates, cursor, self.virtual_bounds);
        }
    }

    /// 在悬停态下按严格 Z-Order 窗口树命中当前光标（前景窗优先遮挡背景窗，子控件与 UIA 严格限制在前景窗内）
    ///
    /// 返回命中的最顶层窗口 `hwnd`（供后台异步 UIA 精确绑定 `ElementFromHandle` 探测子元素）。
    pub fn update_hover_hierarchy(
        &mut self,
        nodes: &[WindowSnapNode],
        cursor: PhysicalPoint,
        uia_for_frontmost: Option<(isize, PhysicalRect)>,
    ) -> Option<isize> {
        if self.phase != SelectionPhase::HoveringCandidate {
            return None;
        }
        match pick_z_ordered_snap_rect(nodes, cursor, self.virtual_bounds, uia_for_frontmost) {
            Some((hwnd, rect)) => {
                self.hovered_candidate = Some(rect);
                Some(hwnd)
            }
            None => {
                self.hovered_candidate = None;
                None
            }
        }
    }

    /// 在未框选时左键按下开始拉框，或在已锁定时对 8 控制柄 / 内部平移发起调整
    pub fn begin_pointer_down(&mut self, cursor: PhysicalPoint, handle_hit_radius_px: i32) -> bool {
        let clamped = clamp_point(cursor, self.virtual_bounds);
        match self.phase {
            SelectionPhase::HoveringCandidate => {
                self.phase = SelectionPhase::DraggingNew { anchor: clamped };
                self.selection = None;
                self.adjustment = None;
                true
            }
            SelectionPhase::DraggingNew { .. } => false,
            SelectionPhase::Locked => match self.hit_test(cursor, handle_hit_radius_px) {
                SelectionHit::Handle(handle) => {
                    if let Some(rect) = self.selection {
                        self.adjustment = Some(ActiveAdjustment::Resize {
                            handle,
                            initial_rect: rect,
                        });
                        return true;
                    }
                    false
                }
                SelectionHit::InsideBody => {
                    if let Some(rect) = self.selection {
                        self.adjustment = Some(ActiveAdjustment::Move {
                            start_cursor: clamped,
                            initial_rect: rect,
                        });
                        return true;
                    }
                    false
                }
                SelectionHit::Outside => false,
            },
        }
    }

    /// 处理拖拽移动或尺寸调整
    pub fn update_pointer_drag(&mut self, cursor: PhysicalPoint) -> bool {
        let clamped = clamp_point(cursor, self.virtual_bounds);
        if let SelectionPhase::DraggingNew { anchor } = self.phase {
            let rect = normalize_rect(anchor, clamped);
            if rect.width() >= 2 && rect.height() >= 2 {
                self.selection = Some(rect);
            } else {
                self.selection = None;
            }
            return true;
        }

        if let Some(adj) = self.adjustment {
            match adj {
                ActiveAdjustment::Move {
                    start_cursor,
                    initial_rect,
                } => {
                    let dx = clamped.x - start_cursor.x;
                    let dy = clamped.y - start_cursor.y;
                    self.selection = Some(translate_clamped(initial_rect, dx, dy, self.virtual_bounds));
                    return true;
                }
                ActiveAdjustment::Resize {
                    handle,
                    initial_rect,
                } => {
                    self.selection = Some(apply_resize_handle(
                        initial_rect,
                        handle,
                        clamped,
                        self.virtual_bounds,
                    ));
                    return true;
                }
            }
        }
        false
    }

    /// 结束拖拽：若用户只是在悬停窗口上单击未拖动，则直接锁定该吸附候选框
    pub fn end_pointer_up(&mut self, cursor: PhysicalPoint) {
        if let SelectionPhase::DraggingNew { anchor } = self.phase {
            let clamped = clamp_point(cursor, self.virtual_bounds);
            let dragged = (clamped.x - anchor.x).abs() >= 3 || (clamped.y - anchor.y).abs() >= 3;
            if dragged {
                let rect = normalize_rect(anchor, clamped);
                if rect.width() >= 2 && rect.height() >= 2 {
                    self.selection = Some(rect);
                    self.phase = SelectionPhase::Locked;
                } else {
                    self.phase = SelectionPhase::HoveringCandidate;
                }
            } else if let Some(cand) = self.hovered_candidate {
                self.selection = Some(cand);
                self.phase = SelectionPhase::Locked;
            } else {
                self.phase = SelectionPhase::HoveringCandidate;
            }
        }
        self.adjustment = None;
    }

    /// 右键回退：已锁定选区时清空回退至重新框选/吸附态
    pub fn reset_to_hover(&mut self) {
        self.phase = SelectionPhase::HoveringCandidate;
        self.selection = None;
        self.adjustment = None;
    }

    /// 键盘方向键 1px 平移当前选区
    pub fn nudge_position(&mut self, dx: i32, dy: i32) -> bool {
        if let Some(rect) = self.selection {
            let next = translate_clamped(rect, dx, dy, self.virtual_bounds);
            if next != rect {
                self.selection = Some(next);
                return true;
            }
        }
        false
    }

    /// `Shift + 方向键` 1px 微调选区右下宽高
    pub fn nudge_size(&mut self, dw: i32, dh: i32) -> bool {
        if let Some(rect) = self.selection {
            let new_right = (rect.right + dw).clamp(rect.left + 2, self.virtual_bounds.right);
            let new_bottom = (rect.bottom + dh).clamp(rect.top + 2, self.virtual_bounds.bottom);
            let next = PhysicalRect::new(rect.left, rect.top, new_right, new_bottom);
            if next != rect {
                self.selection = Some(next);
                return true;
            }
        }
        false
    }

    /// 计算选区 8 个缩放控制柄的中心点物理坐标
    pub fn handle_centers(rect: PhysicalRect) -> [(ResizeHandle, PhysicalPoint); 8] {
        let mx = rect.left + rect.width() / 2;
        let my = rect.top + rect.height() / 2;
        [
            (ResizeHandle::TopLeft, PhysicalPoint::new(rect.left, rect.top)),
            (ResizeHandle::Top, PhysicalPoint::new(mx, rect.top)),
            (ResizeHandle::TopRight, PhysicalPoint::new(rect.right, rect.top)),
            (ResizeHandle::Right, PhysicalPoint::new(rect.right, my)),
            (
                ResizeHandle::BottomRight,
                PhysicalPoint::new(rect.right, rect.bottom),
            ),
            (ResizeHandle::Bottom, PhysicalPoint::new(mx, rect.bottom)),
            (
                ResizeHandle::BottomLeft,
                PhysicalPoint::new(rect.left, rect.bottom),
            ),
            (ResizeHandle::Left, PhysicalPoint::new(rect.left, my)),
        ]
    }

    /// 对当前已锁定选区执行四角控制柄、四条整边缩放带与选区体命中测试（四角优先于四边）
    pub fn hit_test(&self, cursor: PhysicalPoint, handle_radius_px: i32) -> SelectionHit {
        let Some(rect) = self.selection else {
            return SelectionHit::Outside;
        };
        let r = handle_radius_px.max(5);
        // 1. 优先命中四角控制柄，确保小选区角部拉伸不被四边抢占
        for (handle, center) in [
            (ResizeHandle::TopLeft, PhysicalPoint::new(rect.left, rect.top)),
            (ResizeHandle::TopRight, PhysicalPoint::new(rect.right, rect.top)),
            (
                ResizeHandle::BottomRight,
                PhysicalPoint::new(rect.right, rect.bottom),
            ),
            (
                ResizeHandle::BottomLeft,
                PhysicalPoint::new(rect.left, rect.bottom),
            ),
        ] {
            if (cursor.x - center.x).abs() <= r && (cursor.y - center.y).abs() <= r {
                return SelectionHit::Handle(handle);
            }
        }
        // 2. 支持四条整边直接拖拽缩放（无需费力瞄准边中点）
        let in_x_span = cursor.x >= rect.left - r && cursor.x <= rect.right + r;
        let in_y_span = cursor.y >= rect.top - r && cursor.y <= rect.bottom + r;
        if in_x_span && (cursor.y - rect.top).abs() <= r {
            return SelectionHit::Handle(ResizeHandle::Top);
        }
        if in_x_span && (cursor.y - rect.bottom).abs() <= r {
            return SelectionHit::Handle(ResizeHandle::Bottom);
        }
        if in_y_span && (cursor.x - rect.left).abs() <= r {
            return SelectionHit::Handle(ResizeHandle::Left);
        }
        if in_y_span && (cursor.x - rect.right).abs() <= r {
            return SelectionHit::Handle(ResizeHandle::Right);
        }
        if rect.contains(cursor) {
            SelectionHit::InsideBody
        } else {
            SelectionHit::Outside
        }
    }
}

/// 按严格 Z-Order 窗口树命中光标所在的最佳吸附区域：
/// 1) 沿从前到后顺序定位首个包含光标的顶层窗口（前景遮挡背景，绝不穿透误选底层小窗）；
/// 2) 仅在该前景窗内部子控件与同源 UIA 控件中挑选最小包含框，且所有子框严格裁剪于父窗 `frame_rect` 之内。
pub fn pick_z_ordered_snap_rect(
    nodes: &[WindowSnapNode],
    cursor: PhysicalPoint,
    clamp_bounds: PhysicalRect,
    uia_for_frontmost: Option<(isize, PhysicalRect)>,
) -> Option<(isize, PhysicalRect)> {
    for node in nodes {
        let frame = intersect_rect(node.frame_rect, clamp_bounds);
        if frame.width() < 4 || frame.height() < 4 || !frame.contains(cursor) {
            continue;
        }

        let mut best = frame;
        let mut best_area = i64::from(frame.width()) * i64::from(frame.height());

        for child in &node.children {
            let clipped = intersect_rect(*child, frame);
            if clipped.width() < 8 || clipped.height() < 8 || !clipped.contains(cursor) {
                continue;
            }
            let area = i64::from(clipped.width()) * i64::from(clipped.height());
            if area < best_area {
                best_area = area;
                best = clipped;
            }
        }

        if let Some((uia_hwnd, uia_raw)) = uia_for_frontmost {
            if uia_hwnd == node.hwnd {
                let clipped = intersect_rect(uia_raw, frame);
                if clipped.width() >= 8 && clipped.height() >= 8 && clipped.contains(cursor) {
                    let area = i64::from(clipped.width()) * i64::from(clipped.height());
                    if area < best_area {
                        best = clipped;
                    }
                }
            }
        }

        return Some((node.hwnd, best));
    }
    None
}

/// 针对自带外围透明阴影的 `WS_EX_LAYERED` 窗口（如微信/QQ/Qt/Electron 无边框窗），
/// 基于已冻结 1:1 物理像素底图沿四边向内做直线一致性梯度阶跃检测，精准剥离 2..=max_trim_px 的透明阴影留白。
///
/// - 若 `d = 0`（窗口原边界）本身已是清晰阶跃边，立即返回 0 裁切，绝不误裁正常内容；
/// - 仅在中部 60% 直线跨度（避开圆角）上 ≥ 72% 采样点同时跃变且平均色差 ≥ 16 时才收紧该边。
pub fn refine_layered_window_bounds(
    frozen: &BgraImage,
    rect: PhysicalRect,
    max_trim_px: i32,
) -> PhysicalRect {
    let img_bounds = frozen.bounds();
    let clipped = intersect_rect(rect, img_bounds);
    let max_trim = max_trim_px.clamp(0, 20);
    if max_trim < 2 || clipped.width() < 64 || clipped.height() < 64 {
        return clipped;
    }

    let trim_left = detect_edge_shadow_trim(frozen, clipped, EdgeSide::Left, max_trim);
    let trim_right = detect_edge_shadow_trim(frozen, clipped, EdgeSide::Right, max_trim);
    let trim_top = detect_edge_shadow_trim(frozen, clipped, EdgeSide::Top, max_trim);
    let trim_bottom = detect_edge_shadow_trim(frozen, clipped, EdgeSide::Bottom, max_trim);

    let next = PhysicalRect::new(
        clipped.left + trim_left,
        clipped.top + trim_top,
        clipped.right - trim_right,
        clipped.bottom - trim_bottom,
    );
    if next.width() >= 32 && next.height() >= 32 {
        next
    } else {
        clipped
    }
}

#[derive(Clone, Copy)]
enum EdgeSide {
    Left,
    Right,
    Top,
    Bottom,
}

fn detect_edge_shadow_trim(
    frozen: &BgraImage,
    rect: PhysicalRect,
    side: EdgeSide,
    max_trim: i32,
) -> i32 {
    const SAMPLES: i32 = 32;
    const STEP_THRESH: i32 = 14;
    const FLUSH_RATIO: f32 = 0.65;
    const EDGE_RATIO: f32 = 0.72;
    const MIN_MEAN_DIFF: f32 = 16.0;

    let (span_start, span_len) = match side {
        EdgeSide::Left | EdgeSide::Right => {
            let margin = (rect.height() / 5).max(8);
            let len = (rect.height() - margin * 2).max(1);
            (rect.top + margin, len)
        }
        EdgeSide::Top | EdgeSide::Bottom => {
            let margin = (rect.width() / 5).max(8);
            let len = (rect.width() - margin * 2).max(1);
            (rect.left + margin, len)
        }
    };

    let sample_edge_jump = |inset: i32| -> (f32, f32) {
        let mut valid = 0i32;
        let mut strong = 0i32;
        let mut sum_diff = 0i32;
        for i in 0..SAMPLES {
            let along = span_start + (span_len * i) / SAMPLES.max(1);
            let (out_pt, in_pt) = match side {
                EdgeSide::Left => (
                    PhysicalPoint::new(rect.left + inset - 1, along),
                    PhysicalPoint::new(rect.left + inset, along),
                ),
                EdgeSide::Right => (
                    PhysicalPoint::new(rect.right - inset, along),
                    PhysicalPoint::new(rect.right - inset - 1, along),
                ),
                EdgeSide::Top => (
                    PhysicalPoint::new(along, rect.top + inset - 1),
                    PhysicalPoint::new(along, rect.top + inset),
                ),
                EdgeSide::Bottom => (
                    PhysicalPoint::new(along, rect.bottom - inset),
                    PhysicalPoint::new(along, rect.bottom - inset - 1),
                ),
            };
            let (Some(a), Some(b)) = (
                frozen.pixel_at_virtual(out_pt),
                frozen.pixel_at_virtual(in_pt),
            ) else {
                continue;
            };
            let diff = (i32::from(a.r) - i32::from(b.r))
                .abs()
                .max((i32::from(a.g) - i32::from(b.g)).abs())
                .max((i32::from(a.b) - i32::from(b.b)).abs());
            valid += 1;
            sum_diff += diff;
            if diff >= STEP_THRESH {
                strong += 1;
            }
        }
        if valid == 0 {
            return (0.0, 0.0);
        }
        (strong as f32 / valid as f32, sum_diff as f32 / valid as f32)
    };

    // d = 0 若已存在清晰窗体阶跃边界，说明本边无外围透明阴影，直接返回 0 防误裁
    let (r0, m0) = sample_edge_jump(0);
    if r0 >= FLUSH_RATIO && m0 >= MIN_MEAN_DIFF {
        return 0;
    }

    let mut outer_max_mean = m0;
    for d in 1..=max_trim {
        let (ratio, mean) = sample_edge_jump(d);
        if d >= 2 && ratio >= EDGE_RATIO && mean >= MIN_MEAN_DIFF && mean >= outer_max_mean * 1.4 {
            return d;
        }
        if mean > outer_max_mean {
            outer_max_mean = mean;
        }
    }
    0
}

fn intersect_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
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

/// 从可见窗口/UIA 控件候选框中选择包含光标且面积最小的矩形（子控件优先于父窗口）
pub fn pick_smallest_containing_rect(
    candidates: &[PhysicalRect],
    cursor: PhysicalPoint,
    clamp_bounds: PhysicalRect,
) -> Option<PhysicalRect> {
    let mut best: Option<(i64, PhysicalRect)> = None;
    for raw in candidates {
        let clipped = PhysicalRect::new(
            raw.left.max(clamp_bounds.left),
            raw.top.max(clamp_bounds.top),
            raw.right.min(clamp_bounds.right),
            raw.bottom.min(clamp_bounds.bottom),
        );
        if clipped.width() < 4 || clipped.height() < 4 || !clipped.contains(cursor) {
            continue;
        }
        let area = i64::from(clipped.width()) * i64::from(clipped.height());
        if best.is_none_or(|(best_area, _)| area < best_area) {
            best = Some((area, clipped));
        }
    }
    best.map(|(_, r)| r)
}

/// 智能计算悬浮标注工具栏物理位置（默认选区右下外侧，贴近底边翻至上方，全屏选区收入右下内侧）
pub fn compute_toolbar_rect(
    selection: PhysicalRect,
    monitor_bounds: PhysicalRect,
    toolbar_size: PhysicalSize,
    gap_px: i32,
) -> PhysicalRect {
    let tw = toolbar_size.width as i32;
    let th = toolbar_size.height as i32;
    let min_x = monitor_bounds.left + 8;
    let max_x = (monitor_bounds.right - tw - 8).max(min_x);
    let x = (selection.right - tw).clamp(min_x, max_x);

    let below_y = selection.bottom + gap_px;
    let above_y = selection.top - gap_px - th;

    let y = if below_y + th <= monitor_bounds.bottom - 8 {
        below_y
    } else if above_y >= monitor_bounds.top + 8 {
        above_y
    } else {
        (selection.bottom - th - 10).clamp(monitor_bounds.top + 8, (monitor_bounds.bottom - th - 8).max(monitor_bounds.top + 8))
    };

    PhysicalRect::new(x, y, x + tw, y + th)
}

/// 智能计算像素放大镜提示面板位置（默认光标右下，贴近屏幕右/下边缘时自动镜像翻转）
pub fn compute_magnifier_rect(
    cursor: PhysicalPoint,
    monitor_bounds: PhysicalRect,
    box_size: PhysicalSize,
    offset_px: i32,
) -> PhysicalRect {
    let bw = box_size.width as i32;
    let bh = box_size.height as i32;
    let mut x = cursor.x + offset_px;
    let mut y = cursor.y + offset_px;
    if x + bw > monitor_bounds.right - 6 {
        x = cursor.x - offset_px - bw;
    }
    if y + bh > monitor_bounds.bottom - 6 {
        y = cursor.y - offset_px - bh;
    }
    x = x.clamp(monitor_bounds.left + 4, (monitor_bounds.right - bw - 4).max(monitor_bounds.left + 4));
    y = y.clamp(monitor_bounds.top + 4, (monitor_bounds.bottom - bh - 4).max(monitor_bounds.top + 4));
    PhysicalRect::new(x, y, x + bw, y + bh)
}

fn clamp_point(pt: PhysicalPoint, bounds: PhysicalRect) -> PhysicalPoint {
    PhysicalPoint::new(
        pt.x.clamp(bounds.left, bounds.right),
        pt.y.clamp(bounds.top, bounds.bottom),
    )
}

fn normalize_rect(a: PhysicalPoint, b: PhysicalPoint) -> PhysicalRect {
    PhysicalRect::new(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
}

fn translate_clamped(rect: PhysicalRect, dx: i32, dy: i32, bounds: PhysicalRect) -> PhysicalRect {
    let w = rect.width();
    let h = rect.height();
    let max_left = (bounds.right - w).max(bounds.left);
    let max_top = (bounds.bottom - h).max(bounds.top);
    let left = (rect.left + dx).clamp(bounds.left, max_left);
    let top = (rect.top + dy).clamp(bounds.top, max_top);
    PhysicalRect::new(left, top, left + w, top + h)
}

fn apply_resize_handle(
    initial: PhysicalRect,
    handle: ResizeHandle,
    cursor: PhysicalPoint,
    bounds: PhysicalRect,
) -> PhysicalRect {
    let mut l = initial.left;
    let mut t = initial.top;
    let mut r = initial.right;
    let mut b = initial.bottom;
    let c = clamp_point(cursor, bounds);

    match handle {
        ResizeHandle::TopLeft => {
            l = c.x;
            t = c.y;
        }
        ResizeHandle::Top => {
            t = c.y;
        }
        ResizeHandle::TopRight => {
            r = c.x;
            t = c.y;
        }
        ResizeHandle::Right => {
            r = c.x;
        }
        ResizeHandle::BottomRight => {
            r = c.x;
            b = c.y;
        }
        ResizeHandle::Bottom => {
            b = c.y;
        }
        ResizeHandle::BottomLeft => {
            l = c.x;
            b = c.y;
        }
        ResizeHandle::Left => {
            l = c.x;
        }
    }

    let mut norm = PhysicalRect::new(l.min(r), t.min(b), l.max(r), t.max(b));
    if norm.width() < 2 {
        norm.right = (norm.left + 2).min(bounds.right);
    }
    if norm.height() < 2 {
        norm.bottom = (norm.top + 2).min(bounds.bottom);
    }
    norm
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn smallest_candidate_wins_for_child_control_snap() {
        let desktop = PhysicalRect::new(-1920, 0, 2560, 1440);
        let window = PhysicalRect::new(100, 100, 900, 700);
        let button = PhysicalRect::new(200, 200, 320, 240);
        let picked = pick_smallest_containing_rect(
            &[window, button],
            PhysicalPoint::new(250, 220),
            desktop,
        )
        .unwrap();
        assert_eq!(picked, button);
    }

    #[test]
    fn single_click_locks_hovered_window_and_resize_clamps_negative_bounds() {
        let bounds = PhysicalRect::new(-1920, -200, 1920, 1080);
        let mut model = SelectionModel::new(bounds);
        let win = PhysicalRect::new(-1200, 100, -400, 600);
        model.update_hover(&[win], PhysicalPoint::new(-800, 300));
        assert_eq!(model.active_rect(), Some(win));

        model.begin_pointer_down(PhysicalPoint::new(-800, 300), 6);
        model.end_pointer_up(PhysicalPoint::new(-800, 300));
        assert_eq!(model.phase(), SelectionPhase::Locked);
        assert_eq!(model.locked_selection(), Some(win));

        // 拖动左上控制柄尝试越过副屏最左边界 (-1920)
        assert!(model.begin_pointer_down(PhysicalPoint::new(-1200, 100), 6));
        model.update_pointer_drag(PhysicalPoint::new(-5000, -900));
        model.end_pointer_up(PhysicalPoint::new(-5000, -900));
        assert_eq!(
            model.locked_selection(),
            Some(PhysicalRect::new(-1920, -200, -400, 600))
        );
    }

    #[test]
    fn toolbar_flips_above_near_bottom_and_inside_for_fullscreen() {
        let mon = PhysicalRect::new(0, 0, 1920, 1080);
        let tb_size = PhysicalSize::new(420, 40);

        let near_bottom = PhysicalRect::new(400, 900, 1200, 1065);
        let placed_above = compute_toolbar_rect(near_bottom, mon, tb_size, 8);
        assert!(placed_above.bottom <= near_bottom.top);

        let fullscreen = mon;
        let placed_inside = compute_toolbar_rect(fullscreen, mon, tb_size, 8);
        assert!(mon.contains(PhysicalPoint::new(placed_inside.left, placed_inside.top)));
        assert!(placed_inside.bottom <= mon.bottom - 8);
    }

    #[test]
    fn full_edge_hit_test_and_resizing_flag_work() {
        let bounds = PhysicalRect::new(0, 0, 1920, 1080);
        let mut model = SelectionModel::new(bounds);
        model.begin_pointer_down(PhysicalPoint::new(200, 200), 6);
        model.update_pointer_drag(PhysicalPoint::new(600, 500));
        model.end_pointer_up(PhysicalPoint::new(600, 500));
        assert_eq!(model.phase(), SelectionPhase::Locked);

        // 远离边中点仍可命中整条边线
        assert_eq!(
            model.hit_test(PhysicalPoint::new(260, 202), 6),
            SelectionHit::Handle(ResizeHandle::Top)
        );
        assert_eq!(
            model.hit_test(PhysicalPoint::new(598, 250), 6),
            SelectionHit::Handle(ResizeHandle::Right)
        );
        // 角部优先于边线
        assert_eq!(
            model.hit_test(PhysicalPoint::new(202, 202), 6),
            SelectionHit::Handle(ResizeHandle::TopLeft)
        );

        assert!(model.begin_pointer_down(PhysicalPoint::new(260, 202), 6));
        assert!(model.is_resizing());
        model.update_pointer_drag(PhysicalPoint::new(260, 150));
        model.end_pointer_up(PhysicalPoint::new(260, 150));
        assert!(!model.is_resizing());
        assert_eq!(
            model.locked_selection(),
            Some(PhysicalRect::new(200, 150, 600, 500))
        );
    }

    #[test]
    fn space_pan_during_new_selection_drag_preserves_size_and_clamps_bounds() {
        let bounds = PhysicalRect::new(-1920, 0, 1920, 1080);
        let mut model = SelectionModel::new(bounds);
        model.begin_pointer_down(PhysicalPoint::new(100, 100), 6);
        model.update_pointer_drag(PhysicalPoint::new(300, 250));
        assert_eq!(
            model.locked_selection(),
            Some(PhysicalRect::new(100, 100, 300, 250))
        );

        // 按住 Space 向左上方平移 (-150, -50)，跨入副屏负坐标且保持 200x150 宽高不变
        assert!(model.pan_dragging_new(-150, -50, PhysicalPoint::new(300, 250)));
        assert_eq!(
            model.locked_selection(),
            Some(PhysicalRect::new(-50, 50, 150, 200))
        );

        // 尝试越过顶部边界 (0) 应被安全钳位且不压缩高度
        assert!(model.pan_dragging_new(0, -200, PhysicalPoint::new(150, 200)));
        assert_eq!(
            model.locked_selection(),
            Some(PhysicalRect::new(-50, 0, 150, 150))
        );
    }

    #[test]
    fn z_order_snap_blocks_background_windows_and_clips_children_and_uia() {
        let desktop = PhysicalRect::new(0, 0, 1920, 1080);
        let front = WindowSnapNode {
            hwnd: 101,
            frame_rect: PhysicalRect::new(100, 100, 900, 700),
            is_layered_custom_shadow: false,
            children: vec![
                // 故意超出父窗 10px，验证必须被严格裁剪回父窗边框
                PhysicalRect::new(90, 90, 300, 250),
            ],
        };
        let buried_small = WindowSnapNode {
            hwnd: 202,
            frame_rect: PhysicalRect::new(400, 300, 520, 400),
            is_layered_custom_shadow: false,
            children: Vec::new(),
        };
        let nodes = [front, buried_small];

        // 悬停在前景窗内部且被背景小窗重叠的位置：必须命中前景窗(101)，绝不被背景小窗(202)抢占
        let hit_front =
            pick_z_ordered_snap_rect(&nodes, PhysicalPoint::new(450, 350), desktop, None).unwrap();
        assert_eq!(hit_front, (101, PhysicalRect::new(100, 100, 900, 700)));

        // 悬停在前景窗的子控件上：命中子控件且严格裁剪在父窗 [100,100..900,700] 之内
        let hit_child =
            pick_z_ordered_snap_rect(&nodes, PhysicalPoint::new(150, 150), desktop, None).unwrap();
        assert_eq!(hit_child, (101, PhysicalRect::new(100, 100, 300, 250)));

        // 同源 UIA 控件若越出父窗外 8px，必须被父窗 frame_rect 精确裁平
        let oversized_uia = Some((101, PhysicalRect::new(92, 92, 908, 708)));
        let hit_uia = pick_z_ordered_snap_rect(
            &nodes,
            PhysicalPoint::new(600, 500),
            desktop,
            oversized_uia,
        )
        .unwrap();
        assert_eq!(hit_uia, (101, PhysicalRect::new(100, 100, 900, 700)));
    }

    #[test]
    fn refine_layered_window_bounds_strips_transparent_shadow_and_keeps_flush_windows() {
        // 构造 300x240 浅灰桌面背景，其中 [50..250, 40..200] 为带有 8px 外围柔和阴影的实体白窗 [58..242, 48..192]
        let mut img = BgraImage::new_opaque_black(PhysicalPoint::new(0, 0), 300, 240).unwrap();
        for y in 0..240u32 {
            for x in 0..300u32 {
                let idx = ((y * 300 + x) * 4) as usize;
                let (b, g, r) = if (58..242).contains(&x) && (48..192).contains(&y) {
                    (250u8, 250u8, 250u8)
                } else if (50..250).contains(&x) && (40..200).contains(&y) {
                    // 模拟平滑外围阴影渐变（每步衰减 ~3 灰阶）
                    let dist = (58i32 - x as i32)
                        .max(x as i32 - 241)
                        .max(48 - y as i32)
                        .max(y as i32 - 191)
                        .clamp(1, 8);
                    let v = (180 + dist * 3) as u8;
                    (v, v, v)
                } else {
                    (205u8, 205u8, 205u8)
                };
                img.pixels[idx] = b;
                img.pixels[idx + 1] = g;
                img.pixels[idx + 2] = r;
                img.pixels[idx + 3] = 255;
            }
        }

        // 含 8px 透明阴影的窗口外框 [50, 40, 250, 200] 应精准收紧至实体边界 [58, 48, 242, 192]
        let refined =
            refine_layered_window_bounds(&img, PhysicalRect::new(50, 40, 250, 200), 16);
        assert_eq!(refined, PhysicalRect::new(58, 48, 242, 192));

        // 对已经贴合的窗体 [58, 48, 242, 192] 再次精修必须零误裁
        let flush = refine_layered_window_bounds(&img, PhysicalRect::new(58, 48, 242, 192), 16);
        assert_eq!(flush, PhysicalRect::new(58, 48, 242, 192));
    }
}
