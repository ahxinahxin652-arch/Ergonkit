//! 全虚拟桌面冻结截图遮罩原生窗口宿主（共享 DirectComposition 硬件优先 + 软件 D2D 自动降级）
//!
//! @description 创建覆盖全虚拟桌面（支持副屏负坐标）的无边框置顶工具窗，优先采用与贴图共享的 D3D11/Direct2D 1.1/
//!              DirectComposition (`WS_EX_NOREDIRECTIONBITMAP`) 硬件管线：
//!              1) 彻底消除软件 Direct2D 产生的 3 份 CPU 全虚拟桌面冗余像素拷贝（desktop_bmp + 软件后备缓冲 + DWM 重定向缓冲），
//!                 将双屏截图专用内存从 ~80 MB 降至 ~35–42 MB 并将拖动帧率跃升至全 GPU 合成；
//!              2) 内置马赛克选区位图 GPU 缓存（按 `mosaic_revision` 复用），杜绝每帧重传；
//!              3) 截图直接转贴图时零开销复用同一共享 GPU 后端，退出遮罩时先清业务大位图再修剪工作集
//! @author Ahxin
//! @date 2026-12-30

use std::ffi::c_void;
use std::mem::size_of;

use ergonkit_core::common::{DipRect, ErgonError, ErgonResult, PhysicalPoint, PhysicalRect};
use ergonkit_core::screenshot::{AnnotationItem, BgraImage};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Factory,
    ID2D1HwndRenderTarget, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_FLAT, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionTarget, IDCompositionVisual};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGISwapChain1, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, KillTimer, LoadCursorW,
    PostMessageW, RegisterClassExW, SetCursor, SetCursorPos, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, ShowWindow, CS_DBLCLKS, GWLP_USERDATA, IDC_ARROW, IDC_CROSS, IDC_HAND,
    IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, SW_SHOW, WM_APP,
    WM_CHAR, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSEXW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::Vector2;

use super::pin_host::{
    key_move_frame_ms_for_hz, query_current_display_refresh_hz, read_live_arrow_key_mask,
};
use super::raii::{as_pcwstr, to_wide_null};
use crate::diagnostics::{trim_after_heavy_session, VisibleWindowLease};
use crate::graphics::d2d::{D2dRtCanvas, TextFormatCache};
use crate::graphics::{
    bind_swap_chain_target, draw_annotation_item_on_rt, shared_dcomp_active_refs, Canvas2D,
    ColorRgba, SharedDCompLease, TextStyle,
};
use crate::win32::AsyncUiaProber;

/// 异步 UIA 探测完成通知消息 ID
pub const WM_OVERLAY_UIA_UPDATED: u32 = WM_APP + 61;
const OVERLAY_KEY_MOVE_TIMER_ID: usize = 9201;

/// 遮罩与贴图共享鼠标指针形态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayCursor {
    #[default]
    Cross,
    Arrow,
    Hand,
    IBeam,
    SizeAll,
    SizeNWSE,
    SizeNESW,
    SizeWE,
    SizeNS,
}

impl OverlayCursor {
    pub(crate) fn resource_id(self) -> PCWSTR {
        match self {
            Self::Cross => IDC_CROSS,
            Self::Arrow => IDC_ARROW,
            Self::Hand => IDC_HAND,
            Self::IBeam => IDC_IBEAM,
            Self::SizeAll => IDC_SIZEALL,
            Self::SizeNWSE => IDC_SIZENWSE,
            Self::SizeNESW => IDC_SIZENESW,
            Self::SizeWE => IDC_SIZEWE,
            Self::SizeNS => IDC_SIZENS,
        }
    }
}

/// 完整 4 键键盘修饰态快照（供遮罩、贴图与设置页快捷键录制共享）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

/// 同步读取当前 UI 线程消息对应的 Ctrl / Alt / Shift / Win 修饰键按下状态
pub fn read_current_key_modifiers() -> KeyModifiers {
    // SAFETY: GetKeyState 查询当前线程消息队列同步修饰键状态，无副作用
    unsafe {
        let down = |vk: u16| -> bool { (GetKeyState(i32::from(vk)) as u16 & 0x8000) != 0 };
        KeyModifiers {
            ctrl: down(VK_CONTROL.0),
            alt: down(VK_MENU.0),
            shift: down(VK_SHIFT.0),
            win: down(VK_LWIN.0) || down(VK_RWIN.0),
        }
    }
}

/// 截图遮罩 1:1 物理像素安全画布（所有坐标统一使用虚拟桌面有符号物理像素）
pub struct OverlayCanvas<'a> {
    origin: PhysicalPoint,
    factory: &'a ID2D1Factory,
    dwrite: &'a IDWriteFactory,
    rt: &'a ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    dashed_stroke: Option<&'a ID2D1StrokeStyle>,
    desktop_bmp: &'a ID2D1Bitmap,
    mosaic_bmp: &'a mut Option<(u64, PhysicalRect, ID2D1Bitmap)>,
    desktop_size: (u32, u32),
    text_formats: &'a mut TextFormatCache,
}

impl OverlayCanvas<'_> {
    fn to_local_rect(&self, vrect: PhysicalRect) -> D2D_RECT_F {
        D2D_RECT_F {
            left: (vrect.left - self.origin.x) as f32,
            top: (vrect.top - self.origin.y) as f32,
            right: (vrect.right - self.origin.x) as f32,
            bottom: (vrect.bottom - self.origin.y) as f32,
        }
    }

    fn set_color(&self, color: ColorRgba) {
        let c: D2D1_COLOR_F = color.to_d2d();
        // SAFETY: 原地修改复用画刷颜色
        unsafe {
            self.brush.SetColor(&c);
        }
    }

    /// 以指定虚拟桌面左上角为局部 `(0, 0)` 基准，借用共享 `Canvas2D` 绘制器（供共享工具栏直接复用）
    pub fn with_offset_canvas2d(
        &mut self,
        virtual_origin: PhysicalPoint,
        draw_fn: impl FnOnce(&mut dyn Canvas2D),
    ) {
        let mut adapted = D2dRtCanvas {
            rt: self.rt,
            brush: self.brush,
            dwrite: self.dwrite,
            text_formats: self.text_formats,
            offset_x: (virtual_origin.x - self.origin.x) as f32,
            offset_y: (virtual_origin.y - self.origin.y) as f32,
        };
        draw_fn(&mut adapted);
    }

    /// 绘制整张冻结虚拟桌面底图
    pub fn draw_full_frozen_desktop(&mut self) {
        let dst = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: self.desktop_size.0 as f32,
            bottom: self.desktop_size.1 as f32,
        };
        // SAFETY: 绘制已上传的冻结桌面位图
        unsafe {
            self.rt.DrawBitmap(
                self.desktop_bmp,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
        }
    }

    /// 在指定虚拟桌面矩形内原亮绘制冻结底图（穿透半透明黑色遮罩）
    pub fn draw_bright_frozen_region(&mut self, virtual_rect: PhysicalRect) {
        let dst = self.to_local_rect(virtual_rect);
        // SAFETY: 源矩形与目标矩形完全同坐标，1:1 像素对齐无模糊
        unsafe {
            self.rt.DrawBitmap(
                self.desktop_bmp,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&dst),
            );
        }
    }

    /// 按 `revision` 缓存复用动态内存 `BgraImage`（如马赛克预览图），消除每帧 8MB 位图重传抖动
    pub fn draw_cached_bgra_patch(
        &mut self,
        revision: u64,
        image: &BgraImage,
        dest_virtual: PhysicalRect,
    ) {
        let need_upload = self.mosaic_bmp.as_ref().is_none_or(|(rev, rc, _)| {
            revision == u64::MAX || *rev != revision || *rc != dest_virtual
        });
        if need_upload {
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            // SAFETY: 按有效 BGRA 切片上传可复用 Direct2D 位图，版本未变时后续帧零分配零拷贝
            let uploaded = unsafe {
                self.rt.CreateBitmap(
                    D2D_SIZE_U {
                        width: image.width,
                        height: image.height,
                    },
                    Some(image.pixels.as_ptr().cast::<c_void>()),
                    image.stride(),
                    &props,
                )
            };
            if let Ok(bmp) = uploaded {
                *self.mosaic_bmp = Some((revision, dest_virtual, bmp));
            }
        }
        if let Some((_, _, bmp)) = self.mosaic_bmp.as_ref() {
            let dst = self.to_local_rect(dest_virtual);
            // SAFETY: 绘制缓存的马赛克预览位图
            unsafe {
                self.rt.DrawBitmap(
                    bmp,
                    Some(&dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
        }
    }

    /// 清除不再使用的马赛克 GPU 位图缓存以立即释放显存
    pub fn clear_cached_bgra_patch(&mut self) {
        if self.mosaic_bmp.is_some() {
            *self.mosaic_bmp = None;
        }
    }

    /// 兼容接口：临时绘制单帧内存 `BgraImage`
    pub fn draw_bgra_patch(&mut self, image: &BgraImage, dest_virtual: PhysicalRect) {
        self.draw_cached_bgra_patch(u64::MAX, image, dest_virtual);
    }

    /// 绘制严格 1:1 等比正方形像素级放大镜采样块（`half_span_x` / `half_span_y` + 整数 `cell_px`），
    /// 靠近屏幕边缘时仅将有效像素映射到对应格位并保留深色越界衬底，彻底消除矩形拉伸变形与中心准星偏移
    pub fn draw_magnifier_sample(
        &mut self,
        cursor_virtual: PhysicalPoint,
        dest_virtual: PhysicalRect,
        half_span_x: i32,
        half_span_y: i32,
        cell_px: i32,
    ) {
        let cell = cell_px.max(1);
        let lx = cursor_virtual.x - self.origin.x;
        let ly = cursor_virtual.y - self.origin.y;
        let max_w = self.desktop_size.0 as i32;
        let max_h = self.desktop_size.1 as i32;

        self.fill_rect(dest_virtual, ColorRgba::from_rgb_u8(12, 14, 18, 1.0));

        let want_l = lx - half_span_x;
        let want_t = ly - half_span_y;
        let want_r = lx + half_span_x + 1;
        let want_b = ly + half_span_y + 1;

        let src_l = want_l.clamp(0, max_w);
        let src_t = want_t.clamp(0, max_h);
        let src_r = want_r.clamp(0, max_w);
        let src_b = want_b.clamp(0, max_h);
        if src_r <= src_l || src_b <= src_t {
            return;
        }

        let src = D2D_RECT_F {
            left: src_l as f32,
            top: src_t as f32,
            right: src_r as f32,
            bottom: src_b as f32,
        };
        let dst_v = PhysicalRect::new(
            dest_virtual.left + (src_l - want_l) * cell,
            dest_virtual.top + (src_t - want_t) * cell,
            dest_virtual.left + (src_r - want_l) * cell,
            dest_virtual.top + (src_b - want_t) * cell,
        );
        let dst = self.to_local_rect(dst_v);
        // SAFETY: 采用 NEAREST_NEIGHBOR 与整数 cell×cell 严格 1:1 映射呈现锐利正方形像素
        unsafe {
            self.rt.DrawBitmap(
                self.desktop_bmp,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&src),
            );
        }
    }

    /// 在选区裁剪边界内绘制全部已提交与正在拖拽的矢量/文字标注（自动裁剪防越出选区边框）
    pub fn draw_clipped_annotations(
        &mut self,
        clip_virtual: PhysicalRect,
        items: &[AnnotationItem],
        draft: Option<&AnnotationItem>,
    ) {
        let clip = self.to_local_rect(clip_virtual);
        // SAFETY: PushAxisAlignedClip 与下方 PopAxisAlignedClip 严格成对调用
        unsafe {
            self.rt
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        for item in items {
            draw_annotation_item_on_rt(
                self.factory,
                self.dwrite,
                self.rt,
                self.brush,
                self.text_formats,
                self.origin,
                item,
            );
        }
        if let Some(d) = draft {
            draw_annotation_item_on_rt(
                self.factory,
                self.dwrite,
                self.rt,
                self.brush,
                self.text_formats,
                self.origin,
                d,
            );
        }
        // SAFETY: 弹出轴对齐裁剪层
        unsafe {
            self.rt.PopAxisAlignedClip();
        }
    }

    pub fn fill_rect(&mut self, vrect: PhysicalRect, color: ColorRgba) {
        self.set_color(color);
        let r = self.to_local_rect(vrect);
        // SAFETY: 填充物理矩形
        unsafe {
            self.rt.FillRectangle(&r, self.brush);
        }
    }

    pub fn stroke_rect(&mut self, vrect: PhysicalRect, color: ColorRgba, width: f32) {
        self.set_color(color);
        let r = self.to_local_rect(vrect);
        // SAFETY: 描边物理矩形
        unsafe {
            self.rt.DrawRectangle(&r, self.brush, width, None);
        }
    }

    /// 绘制缓存虚线描边物理矩形（供快速截屏虚线剪影轮廓零分配复用）
    pub fn stroke_dashed_rect(&mut self, vrect: PhysicalRect, color: ColorRgba, width: f32) {
        self.set_color(color);
        let r = self.to_local_rect(vrect);
        // SAFETY: 复用会话期缓存的 ID2D1StrokeStyle 绘制虚线矩形，零每帧堆分配
        unsafe {
            self.rt
                .DrawRectangle(&r, self.brush, width, self.dashed_stroke);
        }
    }

    pub fn fill_rounded_rect(&mut self, vrect: PhysicalRect, radius: f32, color: ColorRgba) {
        self.set_color(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: self.to_local_rect(vrect),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: 填充圆角矩形
        unsafe {
            self.rt.FillRoundedRectangle(&rr, self.brush);
        }
    }

    pub fn stroke_rounded_rect(
        &mut self,
        vrect: PhysicalRect,
        radius: f32,
        color: ColorRgba,
        width: f32,
    ) {
        self.set_color(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: self.to_local_rect(vrect),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: 描边圆角矩形
        unsafe {
            self.rt.DrawRoundedRectangle(&rr, self.brush, width, None);
        }
    }

    /// 绘制缓存虚线圆角矩形（供快速截屏尺寸胶囊等精致虚线描边使用）
    pub fn stroke_dashed_rounded_rect(
        &mut self,
        vrect: PhysicalRect,
        radius: f32,
        color: ColorRgba,
        width: f32,
    ) {
        self.set_color(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: self.to_local_rect(vrect),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: 复用会话期缓存的 ID2D1StrokeStyle 绘制虚线圆角矩形
        unsafe {
            self.rt
                .DrawRoundedRectangle(&rr, self.brush, width, self.dashed_stroke);
        }
    }

    pub fn fill_circle(&mut self, center: PhysicalPoint, radius: f32, color: ColorRgba) {
        let r = radius.round() as i32;
        let rect = PhysicalRect::new(center.x - r, center.y - r, center.x + r, center.y + r);
        self.fill_rounded_rect(rect, radius, color);
    }

    pub fn draw_line(
        &mut self,
        p0: PhysicalPoint,
        p1: PhysicalPoint,
        color: ColorRgba,
        width: f32,
    ) {
        self.set_color(color);
        let x0 = (p0.x - self.origin.x) as f32;
        let y0 = (p0.y - self.origin.y) as f32;
        let x1 = (p1.x - self.origin.x) as f32;
        let y1 = (p1.y - self.origin.y) as f32;
        // SAFETY: 绘制抗锯齿线段
        unsafe {
            self.rt.DrawLine(
                Vector2::new(x0, y0),
                Vector2::new(x1, y1),
                self.brush,
                width,
                None,
            );
        }
    }

    pub fn draw_text(&mut self, text: &str, vrect: PhysicalRect, style: TextStyle) {
        if text.is_empty() {
            return;
        }
        let Some(fmt) = self.text_formats.get_or_create(self.dwrite, style) else {
            return;
        };
        let d2d_rect = self.to_local_rect(vrect);
        self.set_color(style.color);
        let utf16 = self.text_formats.encode_utf16(text);
        // SAFETY: 使用缓存的 DirectWrite TextFormat 与复用 UTF-16 缓冲绘制清晰 UI 文本
        unsafe {
            self.rt.DrawText(
                utf16,
                &fmt,
                &d2d_rect,
                self.brush,
                Default::default(),
                Default::default(),
            );
        }
    }

    pub fn to_dip_rect(&self, vrect: PhysicalRect) -> DipRect {
        DipRect::new(
            vrect.left as f32,
            vrect.top as f32,
            vrect.right as f32,
            vrect.bottom as f32,
        )
    }
}

/// 截图遮罩窗口动作返回值（指示宿主是否应继续重绘或立即关闭销毁）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayResponse {
    None,
    Repaint,
    CloseSession,
}

/// 截图遮罩业务代理接口（完全 Safe，不含任何 Win32 指针）
pub trait OverlayWindowDelegate {
    /// 只读暴露冻结全屏底图供宿主一次性零拷贝上传至 Direct2D 位图
    fn frozen_image(&self) -> &BgraImage;
    fn on_attached(&mut self, hwnd_raw: isize, uia_prober: Option<AsyncUiaProber>);
    fn on_paint(&mut self, canvas: &mut OverlayCanvas<'_>);
    fn on_mouse_move(&mut self, virtual_pt: PhysicalPoint) -> (OverlayResponse, OverlayCursor);
    fn on_left_down(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_left_up(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_left_double_click(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_right_up(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers, is_repeat: bool) -> OverlayResponse;
    fn on_key_up(&mut self, _vk: u32, _mods: KeyModifiers) -> OverlayResponse {
        OverlayResponse::None
    }
    fn on_key_move_timer(&mut self, _live_arrow_mask: u8) -> OverlayResponse {
        OverlayResponse::None
    }
    fn on_focus_lost(&mut self) -> OverlayResponse {
        OverlayResponse::None
    }
    fn on_char(&mut self, ch: char) -> OverlayResponse;
    fn on_uia_updated(&mut self) -> OverlayResponse;
    fn on_closed(&mut self);
}

/// 存活截图遮罩句柄包装
#[derive(Clone, Copy)]
pub struct OverlayWindowHandle {
    hwnd: HWND,
}

impl OverlayWindowHandle {
    pub fn raw_hwnd(self) -> isize {
        self.hwnd.0 as isize
    }

    /// 按需启停方向键长按加速定时器（死区仅单次唤醒，松键/失焦立即 KillTimer 归零 CPU）
    pub fn set_key_move_timer(self, interval_ms: Option<u32>) {
        // SAFETY: 定时器绑定至当前存活遮罩窗口，WM_DESTROY 自动清理
        unsafe {
            match interval_ms {
                Some(ms) => {
                    let _ = SetTimer(Some(self.hwnd), OVERLAY_KEY_MOVE_TIMER_ID, ms.max(4), None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), OVERLAY_KEY_MOVE_TIMER_ID);
                }
            }
        }
    }

    /// 读取当前显示器刷新率对应的建议高刷步进帧间隔（60Hz → 16ms，≥120Hz → 8ms）
    pub fn recommended_key_move_frame_ms(self) -> u32 {
        key_move_frame_ms_for_hz(query_current_display_refresh_hz())
    }

    /// 将系统鼠标光标同步移动至指定虚拟桌面物理像素坐标（供方向键微调截屏点时与真实光标精准同步）
    pub fn sync_cursor_pos(self, pt: PhysicalPoint) {
        // SAFETY: SetCursorPos 更新系统物理光标坐标，支持负坐标多屏
        unsafe {
            let _ = SetCursorPos(pt.x, pt.y);
        }
    }

    pub fn close(self) {
        // SAFETY: 异步投递关闭消息触发完整销毁与内存回收
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

struct HardwareDCompOverlay {
    mosaic_bmp: Option<(u64, PhysicalRect, ID2D1Bitmap)>,
    desktop_bmp: Option<ID2D1Bitmap>,
    dashed_stroke: Option<ID2D1StrokeStyle>,
    brush: Option<ID2D1SolidColorBrush>,
    target_bmp: Option<ID2D1Bitmap1>,
    d2d_ctx: Option<ID2D1DeviceContext>,
    dcomp_visual: Option<IDCompositionVisual>,
    dcomp_target: Option<IDCompositionTarget>,
    swap_chain: Option<IDXGISwapChain1>,
    lease: SharedDCompLease,
}

impl Drop for HardwareDCompOverlay {
    fn drop(&mut self) {
        // SAFETY: 严格按「解绑 D2D 目标 → 解绑 DComp 视觉树 → 销毁全屏 SwapChain 与位图 → 冲洗 DWM/D3D11」顺序释放，
        // 迫使显卡驱动与 DWM 当帧立即归还 51 MB 全屏交换链与纹理，杜绝 3–5 秒延迟滞留阶梯
        unsafe {
            if let Some(ctx) = self.d2d_ctx.as_ref() {
                ctx.SetTarget(None);
            }
            if let Some(vis) = self.dcomp_visual.as_ref() {
                let _ = vis.SetContent(None);
            }
            if let Some(tgt) = self.dcomp_target.as_ref() {
                let _ = tgt.SetRoot(None);
            }
        }
        self.mosaic_bmp = None;
        self.desktop_bmp = None;
        self.dashed_stroke = None;
        self.brush = None;
        self.target_bmp = None;
        self.d2d_ctx = None;
        self.dcomp_visual = None;
        self.dcomp_target = None;
        self.swap_chain = None;
        self.lease.flush_after_surface_release();
    }
}

struct SoftwareD2dOverlay {
    mosaic_bmp: Option<(u64, PhysicalRect, ID2D1Bitmap)>,
    desktop_bmp: ID2D1Bitmap,
    dashed_stroke: Option<ID2D1StrokeStyle>,
    brush: ID2D1SolidColorBrush,
    rt: ID2D1HwndRenderTarget,
    dwrite: IDWriteFactory,
    d2d_factory: ID2D1Factory,
}

enum OverlayRenderBackend {
    HardwareDComp(HardwareDCompOverlay),
    SoftwareD2d(SoftwareD2dOverlay),
}

struct OverlayWindowInner {
    origin: PhysicalPoint,
    desktop_size: (u32, u32),
    backend: Option<OverlayRenderBackend>,
    text_formats: TextFormatCache,
    current_cursor: OverlayCursor,
    delegate: Box<dyn OverlayWindowDelegate>,
    window_lease: Option<VisibleWindowLease>,
}

fn create_dashed_stroke(factory: &ID2D1Factory) -> Option<ID2D1StrokeStyle> {
    let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_FLAT,
        endCap: D2D1_CAP_STYLE_FLAT,
        dashCap: D2D1_CAP_STYLE_FLAT,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_CUSTOM,
        ..Default::default()
    };
    let dashes: [f32; 2] = [4.0, 2.5];
    // SAFETY: 在单线程 D2D 工厂创建可复用的会话期虚线样式
    unsafe { factory.CreateStrokeStyle(&stroke_props, Some(&dashes)).ok() }
}

fn init_hardware_overlay(
    hwnd: HWND,
    lease: SharedDCompLease,
    img: &BgraImage,
) -> ErgonResult<HardwareDCompOverlay> {
    // SAFETY: 使用共享 DirectComposition GPU 后端为全虚拟桌面创建无重定向位图的硬件交换链与 GPU 底图
    unsafe {
        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: img.width.max(1),
            Height: img.height.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap_chain = lease
            .dxgi_factory()
            .CreateSwapChainForComposition(lease.dxgi_device(), &sc_desc, None)
            .map_err(|e| ErgonError::Graphics(format!("Overlay SwapChain 失败: {e}")))?;

        let d2d_ctx = lease
            .d2d_device()
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .map_err(|e| ErgonError::Graphics(format!("Overlay DeviceContext 失败: {e}")))?;
        d2d_ctx.SetDpi(96.0, 96.0);

        let target_bmp = bind_swap_chain_target(&swap_chain, &d2d_ctx, D2D1_ALPHA_MODE_IGNORE)?;

        let brush = d2d_ctx
            .CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )
            .map_err(|e| ErgonError::Graphics(format!("Overlay Brush 失败: {e}")))?;

        let bmp_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let rt_ref: &ID2D1RenderTarget = &d2d_ctx;
        let desktop_bmp = rt_ref
            .CreateBitmap(
                D2D_SIZE_U {
                    width: img.width,
                    height: img.height,
                },
                Some(img.pixels.as_ptr().cast::<c_void>()),
                img.stride(),
                &bmp_props,
            )
            .map_err(|e| ErgonError::Graphics(format!("上传冻结桌面 GPU 位图失败: {e}")))?;

        let factory_base: &ID2D1Factory = lease.d2d_factory();
        let dashed_stroke = create_dashed_stroke(factory_base);

        let dcomp_target = lease
            .dcomp_device()
            .CreateTargetForHwnd(hwnd, true)
            .map_err(|e| ErgonError::Graphics(format!("Overlay CreateTargetForHwnd 失败: {e}")))?;
        let dcomp_visual = lease
            .dcomp_device()
            .CreateVisual()
            .map_err(|e| ErgonError::Graphics(format!("Overlay CreateVisual 失败: {e}")))?;
        dcomp_visual
            .SetContent(&swap_chain)
            .map_err(|e| ErgonError::Graphics(format!("Overlay SetContent 失败: {e}")))?;
        dcomp_target
            .SetRoot(&dcomp_visual)
            .map_err(|e| ErgonError::Graphics(format!("Overlay SetRoot 失败: {e}")))?;
        let _ = lease.dcomp_device().Commit();

        Ok(HardwareDCompOverlay {
            mosaic_bmp: None,
            desktop_bmp: Some(desktop_bmp),
            dashed_stroke,
            brush: Some(brush),
            target_bmp: Some(target_bmp),
            d2d_ctx: Some(d2d_ctx),
            dcomp_visual: Some(dcomp_visual),
            dcomp_target: Some(dcomp_target),
            swap_chain: Some(swap_chain),
            lease,
        })
    }
}

fn init_software_overlay(hwnd: HWND, img: &BgraImage) -> ErgonResult<SoftwareD2dOverlay> {
    // SAFETY: 兜底路径——在超宽多屏或不支持 DirectComposition 的环境下回退软件 Direct2D 渲染目标
    unsafe {
        let factory: ID2D1Factory =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| ErgonError::Graphics(format!("D2D1CreateFactory 失败: {e}")))?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| ErgonError::Graphics(format!("DWriteCreateFactory 失败: {e}")))?;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: Default::default(),
            minLevel: Default::default(),
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: img.width,
                height: img.height,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let rt = factory
            .CreateHwndRenderTarget(&rt_props, &hwnd_props)
            .map_err(|e| ErgonError::Graphics(format!("Overlay CreateHwndRenderTarget 失败: {e}")))?;

        let brush = rt
            .CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )
            .map_err(|e| ErgonError::Graphics(format!("Overlay Brush 失败: {e}")))?;

        let bmp_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let desktop_bmp = rt
            .CreateBitmap(
                D2D_SIZE_U {
                    width: img.width,
                    height: img.height,
                },
                Some(img.pixels.as_ptr().cast::<c_void>()),
                img.stride(),
                &bmp_props,
            )
            .map_err(|e| ErgonError::Graphics(format!("上传冻结桌面位图失败: {e}")))?;

        let dashed_stroke = create_dashed_stroke(&factory);
        Ok(SoftwareD2dOverlay {
            mosaic_bmp: None,
            desktop_bmp,
            dashed_stroke,
            brush,
            rt,
            dwrite,
            d2d_factory: factory,
        })
    }
}

/// 创建覆盖全虚拟桌面的无边框置顶冻结截图遮罩窗口（优先共享 DirectComposition 硬件路径，超限自动降级软件 D2D）
pub fn create_screenshot_overlay_window(
    enable_async_uia: bool,
    delegate: Box<dyn OverlayWindowDelegate>,
) -> ErgonResult<OverlayWindowHandle> {
    let class_name = to_wide_null("Ergonkit.ScreenshotOverlayWindow");
    // SAFETY: 获取当前 EXE 模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    // SAFETY: 加载十字准星默认光标
    let cross_cursor = unsafe { LoadCursorW(None, IDC_CROSS) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(overlay_wnd_proc),
        hInstance: hinstance.into(),
        hCursor: cross_cursor,
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册遮罩窗口类
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let (bounds, origin, desktop_size) = {
        let img = delegate.frozen_image();
        (img.bounds(), img.origin, (img.width, img.height))
    };

    // 先检查共享 DirectComposition 硬件后端与纹理上限，决定窗口是否启用 WS_EX_NOREDIRECTIONBITMAP
    let hw_lease = SharedDCompLease::acquire()
        .ok()
        .filter(|l| desktop_size.0 <= l.max_texture_dim() && desktop_size.1 <= l.max_texture_dim());
    let use_hardware = hw_lease.is_some();

    let inner = Box::new(OverlayWindowInner {
        origin,
        desktop_size,
        backend: None,
        text_formats: TextFormatCache::new(),
        current_cursor: OverlayCursor::Cross,
        delegate,
        window_lease: Some(VisibleWindowLease::acquire()),
    });
    let inner_ptr = Box::into_raw(inner);

    let ex_style = if use_hardware {
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP
    } else {
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW
    };

    let wtitle = to_wide_null("ErgonkitOverlay");
    // SAFETY: 创建覆盖全虚拟桌面（含负坐标副屏）的置顶无边框工具窗，不出现在任务栏
    let created = unsafe {
        CreateWindowExW(
            ex_style,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            WS_POPUP | WS_VISIBLE,
            bounds.left,
            bounds.top,
            bounds.width(),
            bounds.height(),
            None,
            None,
            Some(hinstance.into()),
            Some(inner_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: 创建失败立刻回收 Box 防泄露
            unsafe {
                let _ = Box::from_raw(inner_ptr);
            }
            return Err(ErgonError::platform(
                "CreateWindowExW(Overlay)",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    };

    let init_res: ErgonResult<()> = (|| {
        // SAFETY: 在当前主 UI 线程初始化 DirectComposition 硬件或软件 D2D 渲染管线并上传首帧
        unsafe {
            let state = &mut *inner_ptr;
            let backend = if let Some(lease) = hw_lease {
                let hw = init_hardware_overlay(hwnd, lease, state.delegate.frozen_image())?;
                OverlayRenderBackend::HardwareDComp(hw)
            } else {
                let sw = init_software_overlay(hwnd, state.delegate.frozen_image())?;
                OverlayRenderBackend::SoftwareD2d(sw)
            };
            state.backend = Some(backend);

            let prober = if enable_async_uia {
                Some(AsyncUiaProber::start(
                    hwnd.0 as isize,
                    WM_OVERLAY_UIA_UPDATED,
                ))
            } else {
                None
            };
            state.delegate.on_attached(hwnd.0 as isize, prober);

            // 硬件 DirectComposition 立即提交首帧，避免 ShowWindow 瞬间出现空白闪烁
            paint_overlay_frame(state);

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    })();

    if let Err(e) = init_res {
        // SAFETY: 初始化渲染管线失败时立即销毁窗口走 WM_DESTROY 释放内存
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(e);
    }

    Ok(OverlayWindowHandle { hwnd })
}

fn paint_overlay_frame(state: &mut OverlayWindowInner) {
    let OverlayWindowInner {
        origin,
        desktop_size,
        backend,
        text_formats,
        delegate,
        ..
    } = state;

    let Some(active_backend) = backend.as_mut() else {
        return;
    };

    match active_backend {
        OverlayRenderBackend::HardwareDComp(hw) => {
            let (Some(d2d_ctx), Some(brush), Some(desktop_bmp), Some(swap_chain)) = (
                hw.d2d_ctx.as_ref(),
                hw.brush.as_ref(),
                hw.desktop_bmp.as_ref(),
                hw.swap_chain.as_ref(),
            ) else {
                return;
            };
            let factory_base: &ID2D1Factory = hw.lease.d2d_factory();
            let rt_base: &ID2D1RenderTarget = d2d_ctx;
            // SAFETY: 在 GPU DirectComposition SwapChain 上渲染一帧并立刻提交合成
            unsafe {
                d2d_ctx.BeginDraw();
                {
                    let mut canvas = OverlayCanvas {
                        origin: *origin,
                        factory: factory_base,
                        dwrite: hw.lease.dwrite(),
                        rt: rt_base,
                        brush,
                        dashed_stroke: hw.dashed_stroke.as_ref(),
                        desktop_bmp,
                        mosaic_bmp: &mut hw.mosaic_bmp,
                        desktop_size: *desktop_size,
                        text_formats,
                    };
                    delegate.on_paint(&mut canvas);
                }
                if d2d_ctx.EndDraw(None, None).is_ok() {
                    let _ = swap_chain.Present(0, Default::default());
                    let _ = hw.lease.dcomp_device().Commit();
                }
            }
        }
        OverlayRenderBackend::SoftwareD2d(sw) => {
            let rt_base: &ID2D1RenderTarget = &sw.rt;
            // SAFETY: 兜底软件 Direct2D 渲染路径
            unsafe {
                sw.rt.BeginDraw();
                {
                    let mut canvas = OverlayCanvas {
                        origin: *origin,
                        factory: &sw.d2d_factory,
                        dwrite: &sw.dwrite,
                        rt: rt_base,
                        brush: &sw.brush,
                        dashed_stroke: sw.dashed_stroke.as_ref(),
                        desktop_bmp: &sw.desktop_bmp,
                        mosaic_bmp: &mut sw.mosaic_bmp,
                        desktop_size: *desktop_size,
                        text_formats,
                    };
                    delegate.on_paint(&mut canvas);
                }
                let _ = sw.rt.EndDraw(None, None);
            }
        }
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: 绑定创建参数指针至 GWLP_USERDATA
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return LRESULT(1);
    }

    // SAFETY: 读取窗口关联状态指针
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut OverlayWindowInner;
    if ptr.is_null() {
        // SAFETY: 默认处理
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_DESTROY {
        // SAFETY: 先停止定时器、解绑指针、彻底冲洗并释放全屏 GPU/D2D 渲染后端，再回调 delegate.on_closed() 执行错峰导出并释放 frozen/UIA；
        // 最后归还窗口租约并在共享 GPU 归零时触发进程堆压缩 + 冷页精准回收（活跃设置窗即时温和保活 ~10 MB 热页）
        unsafe {
            let _ = KillTimer(Some(hwnd), OVERLAY_KEY_MOVE_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            boxed.backend = None;
            boxed.delegate.on_closed();
            boxed.window_lease = None;
            drop(boxed);
            let _ = trim_after_heavy_session(shared_dcomp_active_refs() == 0);
        }
        return LRESULT(0);
    }

    // SAFETY: ptr 在 WM_DESTROY 前始终有效且单线程访问
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            // SAFETY: 按当前命中区状态动态切换系统标准鼠标指针
            unsafe {
                if let Ok(cur) = LoadCursorW(None, state.current_cursor.resource_id()) {
                    let _ = SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let vpt = client_lparam_to_virtual(lparam, state.origin);
            let (resp, cursor) = state.delegate.on_mouse_move(vpt);
            if cursor != state.current_cursor {
                state.current_cursor = cursor;
                // SAFETY: 立即应用新光标避免延迟到下次 WM_SETCURSOR
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, cursor.resource_id()) {
                        let _ = SetCursor(Some(cur));
                    }
                }
            }
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // SAFETY: 捕获鼠标确保拖拽移出显示器边缘仍可正常接收消息
            unsafe {
                let _ = SetCapture(hwnd);
            }
            let vpt = client_lparam_to_virtual(lparam, state.origin);
            let resp = state.delegate.on_left_down(vpt);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: 释放鼠标捕获
            unsafe {
                let _ = ReleaseCapture();
            }
            let vpt = client_lparam_to_virtual(lparam, state.origin);
            let resp = state.delegate.on_left_up(vpt);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let vpt = client_lparam_to_virtual(lparam, state.origin);
            let resp = state.delegate.on_left_double_click(vpt);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let vpt = client_lparam_to_virtual(lparam, state.origin);
            let resp = state.delegate.on_right_up(vpt);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let is_repeat = ((lparam.0 as usize) & (1usize << 30)) != 0;
            let mods = read_current_key_modifiers();
            let resp = state.delegate.on_key_down(vk, mods, is_repeat);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let mods = read_current_key_modifiers();
            let resp = state.delegate.on_key_up(vk, mods);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == OVERLAY_KEY_MOVE_TIMER_ID => {
            let live_mask = read_live_arrow_key_mask();
            let resp = state.delegate.on_key_move_timer(live_mask);
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let resp = state.delegate.on_focus_lost();
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                let resp = state.delegate.on_char(ch);
                apply_overlay_response(hwnd, resp);
            }
            LRESULT(0)
        }
        WM_OVERLAY_UIA_UPDATED => {
            let resp = state.delegate.on_uia_updated();
            apply_overlay_response(hwnd, resp);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint / EndPaint 清除系统脏区并提交 DirectComposition/D2D 渲染帧
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            paint_overlay_frame(state);
            // SAFETY: 结束本次绘制周期
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: 立即销毁遮罩窗释放全屏位图资源
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => {
            // SAFETY: 默认消息处理
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn client_lparam_to_virtual(lparam: LPARAM, origin: PhysicalPoint) -> PhysicalPoint {
    let cx = i32::from((lparam.0 & 0xFFFF) as i16);
    let cy = i32::from(((lparam.0 >> 16) & 0xFFFF) as i16);
    PhysicalPoint::new(origin.x + cx, origin.y + cy)
}

fn apply_overlay_response(hwnd: HWND, resp: OverlayResponse) {
    match resp {
        OverlayResponse::None => {}
        OverlayResponse::Repaint => {
            // SAFETY: 请求立刻重绘遮罩客户区（Win32 自动合并高频鼠标移动脏区）
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        OverlayResponse::CloseSession => {
            // SAFETY: 立即销毁遮罩窗口结束本次截图会话
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}
