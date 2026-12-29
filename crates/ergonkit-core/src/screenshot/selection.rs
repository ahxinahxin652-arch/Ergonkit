//! 截图选区状态机、窗口智能吸附、8 控制柄缩放与浮层防出屏布局
//!
//! @description 纯逻辑管理「悬停窗口自动吸附 → 拖拽新建框选 → 8 控制柄缩放/平移/1px 键盘微调」完整选区生命周期，
//!              并提供跨屏混合 DPI 安全的工具栏与放大镜避让翻转算法
//! @author Ahxin
//! @date 2026-12-28

use crate::common::{PhysicalPoint, PhysicalRect, PhysicalSize};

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
}
