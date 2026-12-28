//! 全虚拟桌面冻结截图遮罩原生窗口宿主
//!
//! @description 创建覆盖全虚拟桌面（支持副屏负坐标）的无边框置顶工具窗，以 96 DPI (1:1 物理像素) Direct2D 渲染冻结底图、
//!              像素放大镜与标注图元；销毁时立即释放全屏位图并修剪工作集内存
//! @author Ahxin
//! @date 2026-12-28

use std::ffi::c_void;
use std::mem::size_of;

use ergonkit_core::common::{
    DipRect, ErgonError, ErgonResult, PhysicalPoint, PhysicalRect,
};
use ergonkit_core::screenshot::{AnnotationItem, BgraImage};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW, PostMessageW,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, CS_DBLCLKS,
    GWLP_USERDATA, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, SW_SHOW, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCCREATE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::Vector2;

use super::raii::{as_pcwstr, to_wide_null};
use crate::diagnostics::trim_process_working_set;
use crate::graphics::{
    draw_annotation_item_on_rt, ColorRgba, FontWeight, TextAlign, TextStyle,
};
use crate::win32::AsyncUiaProber;

/// 异步 UIA 探测完成通知消息 ID
pub const WM_OVERLAY_UIA_UPDATED: u32 = WM_APP + 61;

/// 截图遮罩鼠标指针形态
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
    fn resource_id(self) -> PCWSTR {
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

/// 键盘修饰键快照
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyModifiers {
    pub ctrl: bool,
    pub shift: bool,
}

/// 截图遮罩 1:1 物理像素安全画布（所有坐标统一使用虚拟桌面有符号物理像素）
pub struct OverlayCanvas<'a> {
    origin: PhysicalPoint,
    factory: &'a ID2D1Factory,
    dwrite: &'a IDWriteFactory,
    rt: &'a ID2D1HwndRenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    desktop_bmp: &'a ID2D1Bitmap,
    desktop_size: (u32, u32),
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

    /// 将一张动态内存 `BgraImage`（如实时马赛克预览图）绘制到虚拟桌面目标位置
    pub fn draw_bgra_patch(&mut self, image: &BgraImage, dest_virtual: PhysicalRect) {
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let dst = self.to_local_rect(dest_virtual);
        // SAFETY: 按有效 BGRA 切片创建临时 Direct2D 位图并绘制，作用域结束自动释放
        unsafe {
            if let Ok(bmp) = self.rt.CreateBitmap(
                D2D_SIZE_U {
                    width: image.width,
                    height: image.height,
                },
                Some(image.pixels.as_ptr().cast::<c_void>()),
                image.stride(),
                &props,
            ) {
                self.rt.DrawBitmap(
                    &bmp,
                    Some(&dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
        }
    }

    /// 绘制最近邻像素级放大镜采样块（`half_span = 5` 即 `11x11` 像素网格）
    pub fn draw_magnifier_sample(
        &mut self,
        cursor_virtual: PhysicalPoint,
        dest_virtual: PhysicalRect,
        half_span: i32,
    ) {
        let lx = (cursor_virtual.x - self.origin.x) as f32;
        let ly = (cursor_virtual.y - self.origin.y) as f32;
        let span = half_span as f32;
        let max_w = self.desktop_size.0 as f32;
        let max_h = self.desktop_size.1 as f32;

        let src = D2D_RECT_F {
            left: (lx - span).clamp(0.0, (max_w - 1.0).max(0.0)),
            top: (ly - span).clamp(0.0, (max_h - 1.0).max(0.0)),
            right: (lx + span + 1.0).clamp(1.0, max_w),
            bottom: (ly + span + 1.0).clamp(1.0, max_h),
        };
        let dst = self.to_local_rect(dest_virtual);
        // SAFETY: 采用 NEAREST_NEIGHBOR 插值呈现锐利像素颗粒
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
        let family = to_wide_null("Segoe UI Variable Text");
        let locale = to_wide_null("zh-CN");
        let weight = match style.weight {
            FontWeight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
            FontWeight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            FontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
        };
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let d2d_rect = self.to_local_rect(vrect);

        // SAFETY: 使用 DirectWrite 绘制清晰 UI 文本
        unsafe {
            let Ok(fmt) = self.dwrite.CreateTextFormat(
                as_pcwstr(&family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size_dip,
                as_pcwstr(&locale),
            ) else {
                return;
            };
            let _ = fmt.SetTextAlignment(match style.align {
                TextAlign::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = fmt.SetParagraphAlignment(if style.vcenter {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            let _ = fmt.SetWordWrapping(if style.wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            self.set_color(style.color);
            self.rt.DrawText(
                &utf16,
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
    fn on_attached(&mut self, hwnd_raw: isize, uia_prober: Option<AsyncUiaProber>);
    fn on_paint(&mut self, canvas: &mut OverlayCanvas<'_>);
    fn on_mouse_move(&mut self, virtual_pt: PhysicalPoint) -> (OverlayResponse, OverlayCursor);
    fn on_left_down(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_left_up(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_left_double_click(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_right_up(&mut self, virtual_pt: PhysicalPoint) -> OverlayResponse;
    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> OverlayResponse;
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

    pub fn close(self) {
        // SAFETY: 异步投递关闭消息触发完整销毁与内存回收
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

struct OverlayWindowInner {
    origin: PhysicalPoint,
    desktop_size: (u32, u32),
    d2d_factory: Option<ID2D1Factory>,
    dwrite: Option<IDWriteFactory>,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    desktop_bmp: Option<ID2D1Bitmap>,
    current_cursor: OverlayCursor,
    delegate: Box<dyn OverlayWindowDelegate>,
}

/// 创建覆盖全虚拟桌面的无边框置顶冻结截图遮罩窗口
pub fn create_screenshot_overlay_window(
    frozen_image: &BgraImage,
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

    let bounds = frozen_image.bounds();
    let inner = Box::new(OverlayWindowInner {
        origin: frozen_image.origin,
        desktop_size: (frozen_image.width, frozen_image.height),
        d2d_factory: None,
        dwrite: None,
        rt: None,
        brush: None,
        desktop_bmp: None,
        current_cursor: OverlayCursor::Cross,
        delegate,
    });
    let inner_ptr = Box::into_raw(inner);

    let wtitle = to_wide_null("ErgonkitOverlay");
    // SAFETY: 创建覆盖全虚拟桌面（含负坐标副屏）的置顶无边框工具窗，不出现在任务栏
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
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

    // 初始化 96 DPI (1:1 物理像素) Direct2D 渲染目标并上传冻结桌面位图
    let init_res: ErgonResult<()> = (|| {
        // SAFETY: 在当前主 UI 线程初始化 Direct2D 与 DirectWrite
        unsafe {
            let state = &mut *inner_ptr;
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
                    width: frozen_image.width,
                    height: frozen_image.height,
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
            let bmp = rt
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: frozen_image.width,
                        height: frozen_image.height,
                    },
                    Some(frozen_image.pixels.as_ptr().cast::<c_void>()),
                    frozen_image.stride(),
                    &bmp_props,
                )
                .map_err(|e| ErgonError::Graphics(format!("上传冻结桌面位图失败: {e}")))?;

            state.d2d_factory = Some(factory);
            state.dwrite = Some(dwrite);
            state.rt = Some(rt);
            state.brush = Some(brush);
            state.desktop_bmp = Some(bmp);

            let prober = if enable_async_uia {
                Some(AsyncUiaProber::start(hwnd.0 as isize, WM_OVERLAY_UIA_UPDATED))
            } else {
                None
            };
            state.delegate.on_attached(hwnd.0 as isize, prober);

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
        // SAFETY: 先解绑指针、彻底释放全屏 Direct2D 位图与渲染器、修剪工作集，再通知业务层回收会话
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            boxed.desktop_bmp = None;
            boxed.brush = None;
            boxed.rt = None;
            boxed.dwrite = None;
            boxed.d2d_factory = None;
            trim_process_working_set();
            boxed.delegate.on_closed();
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
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            // SAFETY: 读取当前线程消息同步的 Ctrl / Shift 按键按下状态
            let mods = unsafe {
                KeyModifiers {
                    ctrl: (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0,
                    shift: (GetKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0,
                }
            };
            let resp = state.delegate.on_key_down(vk, mods);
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
            // SAFETY: BeginPaint / EndPaint 配对清除脏区并渲染冻结桌面与选区浮层
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                if let (
                    Some(factory),
                    Some(dwrite),
                    Some(rt),
                    Some(brush),
                    Some(desktop_bmp),
                ) = (
                    state.d2d_factory.as_ref(),
                    state.dwrite.as_ref(),
                    state.rt.as_ref(),
                    state.brush.as_ref(),
                    state.desktop_bmp.as_ref(),
                ) {
                    rt.BeginDraw();
                    {
                        let mut canvas = OverlayCanvas {
                            origin: state.origin,
                            factory,
                            dwrite,
                            rt,
                            brush,
                            desktop_bmp,
                            desktop_size: state.desktop_size,
                        };
                        state.delegate.on_paint(&mut canvas);
                    }
                    let _ = rt.EndDraw(None, None);
                }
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
            // SAFETY: 请求立刻重绘遮罩客户区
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

/// 兼容预留：屏蔽未使用导入告警
#[allow(dead_code)]
const _KEEP_LINEAR: windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE =
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
#[allow(dead_code)]
type _KeepRect = RECT;
