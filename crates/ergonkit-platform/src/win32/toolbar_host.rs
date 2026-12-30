//! 独立透明分层浮动工具栏窗口宿主（FloatingToolbarWindow）
//!
//! @description 为桌面贴图提供零 D3D11 常驻开销、逐像素抗锯齿圆角与透明缝隙穿透的独立浮窗工具栏
//!              （基于 WIC 32bppPBGRA + 软件 Direct2D + UpdateLayeredWindow + WS_EX_NOACTIVATE），不抢占贴图键盘焦点
//! @author Ahxin
//! @date 2026-12-29

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use ergonkit_core::common::{DipPoint, ErgonError, ErgonResult, PhysicalRect};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW, PostMessageW,
    RegisterClassExW, SetCursor, SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    GWLP_USERDATA, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOSENDCHANGING,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_SETCURSOR,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::raii::{as_pcwstr, to_wide_null};
use crate::graphics::d2d::{D2dRtCanvas, TextFormatCache};
use crate::graphics::{Canvas2D, ColorRgba};

const WM_TOOLBAR_REPAINT: u32 = WM_APP + 71;

/// 独立浮动工具栏点击响应（避免回调内部重入修改窗口状态产生别名冲突）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarResponse {
    None,
    Repaint,
    ResizeAndRepaint(PhysicalRect),
    CloseToolbar,
}

/// 独立悬浮工具栏事件代理接口（完全 Safe）
pub trait FloatingToolbarDelegate {
    fn on_paint(&mut self, canvas: &mut dyn Canvas2D, width_px: u32, height_px: u32);
    /// 返回 `(是否需要重绘, 是否命中可点击控件显示手型光标)`
    fn on_mouse_move(&mut self, local_pt: DipPoint) -> (bool, bool);
    fn on_mouse_leave(&mut self) -> bool;
    fn on_left_down(&mut self, local_pt: DipPoint) -> bool;
    fn on_left_up(&mut self, local_pt: DipPoint) -> ToolbarResponse;
    fn on_closed(&mut self);
}

/// 存活独立浮动工具栏窗口句柄包装
#[derive(Clone, Copy, Debug)]
pub struct FloatingToolbarHandle {
    hwnd: HWND,
}

impl FloatingToolbarHandle {
    /// 同步调整工具栏位置或尺寸（纯位移且尺寸未变时零重绘 `< 0.1 ms`；尺寸变化时重建表面并提交）
    pub fn set_bounds(self, bounds: PhysicalRect) {
        let w = bounds.width().max(1) as u32;
        let h = bounds.height().max(1) as u32;
        // SAFETY: 在主 UI 线程读取有效窗口关联状态并更新位置/分层表面
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut FloatingToolbarInner;
            if ptr.is_null() {
                return;
            }
            let state = &mut *ptr;
            let size_changed = state.width != w || state.height != h;
            state.origin_x = bounds.left;
            state.origin_y = bounds.top;

            if size_changed {
                state.width = w;
                state.height = h;
                let _ = state.recreate_surface(w, h);
                state.present_layered(self.hwnd);
            } else {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    bounds.left,
                    bounds.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
                );
            }
        }
    }

    /// 若新包围盒与当前工具栏尺寸完全一致，则原地同步缓存原点并返回原始 HWND 供 `DeferWindowPos` 与贴图单帧原子平移；
    /// 若工具栏尺寸变化，返回 `None` 交由调用方走 `set_bounds` 重建表面
    pub fn prepare_same_size_move(self, bounds: PhysicalRect) -> Option<isize> {
        let w = bounds.width().max(1) as u32;
        let h = bounds.height().max(1) as u32;
        // SAFETY: 在主 UI 线程读写当前有效工具栏状态
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut FloatingToolbarInner;
            if ptr.is_null() {
                return None;
            }
            let state = &mut *ptr;
            if state.width != w || state.height != h {
                return None;
            }
            state.origin_x = bounds.left;
            state.origin_y = bounds.top;
            Some(self.hwnd.0 as isize)
        }
    }

    /// 异步请求重绘分层工具栏表面（可安全从任意回调或代理内部重入调用）
    pub fn request_repaint(self) {
        // SAFETY: 投递轻量重绘消息避免同步重入借用冲突
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_TOOLBAR_REPAINT, WPARAM(0), LPARAM(0));
        }
    }

    /// 立即隐藏并异步销毁工具栏窗口（释放全部 WIC/D2D/DIB 资源）
    pub fn close(self) {
        // SAFETY: 先瞬间隐藏消除视觉残留，再投递 WM_CLOSE 安全销毁避免 wndproc 重入 UAF
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// 32bpp 预乘 Alpha DIB 内存表面（RAII 自动恢复旧对象并销毁 HBITMAP 与内存 DC）
struct LayeredDibSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *mut u8,
    width: u32,
    height: u32,
}

impl LayeredDibSurface {
    fn create(width: u32, height: u32) -> ErgonResult<Self> {
        let w = width.max(1);
        let h = height.max(1);
        // SAFETY: 创建兼容内存 DC 与 32bpp 自顶向下 DIB 供 UpdateLayeredWindow 提交
        unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() || mem_dc.0.is_null() {
                return Err(ErgonError::Graphics(String::from(
                    "Toolbar CreateCompatibleDC 失败",
                )));
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = match CreateDIBSection(
                Some(mem_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(b) if !b.is_invalid() && !b.0.is_null() && !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(mem_dc);
                    return Err(ErgonError::Graphics(String::from(
                        "Toolbar CreateDIBSection 失败",
                    )));
                }
            };
            let old_obj = SelectObject(mem_dc, bitmap.into());
            Ok(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits_ptr: bits.cast::<u8>(),
                width: w,
                height: h,
            })
        }
    }

    fn byte_len(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }

    fn stride(&self) -> u32 {
        self.width.saturating_mul(4)
    }
}

impl Drop for LayeredDibSurface {
    fn drop(&mut self) {
        // SAFETY: 严格按「恢复旧选入对象 → 删除位图 → 删除内存 DC」顺序释放全部 GDI 句柄
        unsafe {
            if !self.mem_dc.is_invalid() && !self.mem_dc.0.is_null() {
                if !self.old_obj.is_invalid() && !self.old_obj.0.is_null() {
                    let _ = SelectObject(self.mem_dc, self.old_obj);
                }
                if !self.bitmap.is_invalid() && !self.bitmap.0.is_null() {
                    let _ = DeleteObject(self.bitmap.into());
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

struct FloatingToolbarInner {
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    wic_factory: Option<IWICImagingFactory>,
    d2d_factory: Option<ID2D1Factory>,
    dwrite: Option<IDWriteFactory>,
    wic_bitmap: Option<IWICBitmap>,
    rt: Option<ID2D1RenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    dib: Option<LayeredDibSurface>,
    text_formats: TextFormatCache,
    tracking_leave: bool,
    over_interactive: bool,
    delegate: Box<dyn FloatingToolbarDelegate>,
    window_lease: Option<crate::diagnostics::VisibleWindowLease>,
}

impl FloatingToolbarInner {
    fn init_factories(&mut self) -> ErgonResult<()> {
        // SAFETY: 在当前主 UI 线程初始化软件 WIC / Direct2D / DirectWrite 工厂
        unsafe {
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| ErgonError::Graphics(format!("Toolbar WIC 工厂失败: {e}")))?;
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| ErgonError::Graphics(format!("Toolbar D2D 工厂失败: {e}")))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| ErgonError::Graphics(format!("Toolbar DirectWrite 失败: {e}")))?;

            self.wic_factory = Some(wic);
            self.d2d_factory = Some(d2d);
            self.dwrite = Some(dwrite);
        }
        Ok(())
    }

    fn recreate_surface(&mut self, width: u32, height: u32) -> ErgonResult<()> {
        let w = width.max(1);
        let h = height.max(1);
        let (Some(wic), Some(d2d)) = (self.wic_factory.as_ref(), self.d2d_factory.as_ref()) else {
            return Err(ErgonError::Graphics(String::from("Toolbar 渲染工厂未就绪")));
        };

        // SAFETY: 重建预乘 Alpha 软件 WIC 渲染目标与配对 DIB 缓冲
        unsafe {
            let wic_bmp = wic
                .CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand)
                .map_err(|e| ErgonError::Graphics(format!("Toolbar CreateBitmap 失败: {e}")))?;

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: Default::default(),
                minLevel: Default::default(),
            };
            let rt = d2d
                .CreateWicBitmapRenderTarget(&wic_bmp, &rt_props)
                .map_err(|e| {
                    ErgonError::Graphics(format!("Toolbar CreateWicBitmapRenderTarget 失败: {e}"))
                })?;

            let brush = rt
                .CreateSolidColorBrush(&ColorRgba::TRANSPARENT.to_d2d(), None)
                .map_err(|e| ErgonError::Graphics(format!("Toolbar Brush 失败: {e}")))?;

            let dib = LayeredDibSurface::create(w, h)?;

            self.wic_bitmap = Some(wic_bmp);
            self.rt = Some(rt);
            self.brush = Some(brush);
            self.dib = Some(dib);
        }
        Ok(())
    }

    fn present_layered(&mut self, hwnd: HWND) {
        let (Some(rt), Some(brush), Some(dwrite), Some(wic_bmp), Some(dib)) = (
            self.rt.as_ref(),
            self.brush.as_ref(),
            self.dwrite.as_ref(),
            self.wic_bitmap.as_ref(),
            self.dib.as_ref(),
        ) else {
            return;
        };

        // SAFETY: 绘制至软件预乘 Alpha WIC 位图 → 拷入 32bpp DIB → 通过 UpdateLayeredWindow 原子提交透明分层窗口
        unsafe {
            rt.BeginDraw();
            {
                let mut canvas = D2dRtCanvas {
                    rt,
                    brush,
                    dwrite,
                    text_formats: &mut self.text_formats,
                    offset_x: 0.0,
                    offset_y: 0.0,
                };
                canvas.clear(ColorRgba::TRANSPARENT);
                self.delegate.on_paint(&mut canvas, self.width, self.height);
            }
            if rt.EndDraw(None, None).is_err() {
                return;
            }

            let dst_slice = std::slice::from_raw_parts_mut(dib.bits_ptr, dib.byte_len());
            if wic_bmp
                .CopyPixels(ptr::null(), dib.stride(), dst_slice)
                .is_err()
            {
                return;
            }

            let pt_dst = POINT {
                x: self.origin_x,
                y: self.origin_y,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: self.width as i32,
                cy: self.height as i32,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pt_dst),
                Some(&size),
                Some(dib.mem_dc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

/// 创建附着于指定宿主（如桌面贴图窗口）之上的透明分层浮动工具栏窗口
pub fn create_floating_toolbar_window(
    owner_hwnd_raw: Option<isize>,
    bounds: PhysicalRect,
    delegate: Box<dyn FloatingToolbarDelegate>,
) -> ErgonResult<FloatingToolbarHandle> {
    let class_name = to_wide_null("Ergonkit.FloatingToolbarWindow");
    // SAFETY: 获取当前 EXE 模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    // SAFETY: 加载标准默认指针
    let arrow_cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(toolbar_wnd_proc),
        hInstance: hinstance.into(),
        hCursor: arrow_cursor,
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册浮动工具栏窗口类
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let w = bounds.width().max(1) as u32;
    let h = bounds.height().max(1) as u32;
    let inner = Box::new(FloatingToolbarInner {
        origin_x: bounds.left,
        origin_y: bounds.top,
        width: w,
        height: h,
        wic_factory: None,
        d2d_factory: None,
        dwrite: None,
        wic_bitmap: None,
        rt: None,
        brush: None,
        dib: None,
        text_formats: TextFormatCache::new(),
        tracking_leave: false,
        over_interactive: false,
        delegate,
        window_lease: Some(crate::diagnostics::VisibleWindowLease::acquire()),
    });
    let inner_ptr = Box::into_raw(inner);

    let owner = owner_hwnd_raw.map(|raw| HWND(raw as *mut c_void));
    let wtitle = to_wide_null("ErgonkitToolbar");
    // SAFETY: 创建分层置顶不抢焦工具浮窗；owner 绑定对应贴图窗确保 Z-order 始终浮于贴图上方
    let created = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            WS_POPUP,
            bounds.left,
            bounds.top,
            w as i32,
            h as i32,
            owner,
            None,
            Some(hinstance.into()),
            Some(inner_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: 创建失败立即释放 Box 防泄露
            unsafe {
                let _ = Box::from_raw(inner_ptr);
            }
            return Err(ErgonError::platform(
                "CreateWindowExW(FloatingToolbar)",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    };

    let init_res: ErgonResult<()> = (|| {
        // SAFETY: 首帧先完成分层像素渲染再 ShowWindow(SW_SHOWNOACTIVATE)，彻底杜绝黑/白闪帧
        unsafe {
            let state = &mut *inner_ptr;
            state.init_factories()?;
            state.recreate_surface(w, h)?;
            state.present_layered(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(())
    })();

    if let Err(e) = init_res {
        // SAFETY: 初始化失败时销毁浮窗释放内存
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(e);
    }

    Ok(FloatingToolbarHandle { hwnd })
}

unsafe extern "system" fn toolbar_wnd_proc(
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
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut FloatingToolbarInner;
    if ptr.is_null() {
        // SAFETY: 默认消息处理
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_DESTROY {
        // SAFETY: 先解绑状态指针、释放全部 WIC/D2D/DIB 资源，再回调 on_closed
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            boxed.dib = None;
            boxed.brush = None;
            boxed.rt = None;
            boxed.wic_bitmap = None;
            boxed.dwrite = None;
            boxed.d2d_factory = None;
            boxed.wic_factory = None;
            boxed.delegate.on_closed();
            boxed.window_lease = None;
            drop(boxed);
            let _ = crate::diagnostics::trim_working_set_if_idle();
        }
        return LRESULT(0);
    }

    // SAFETY: ptr 在 WM_DESTROY 前始终有效且仅在主 UI 线程访问
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let cur_id = if state.over_interactive {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            // SAFETY: 悬停按钮时显示手型光标
            unsafe {
                if let Ok(cur) = LoadCursorW(None, cur_id) {
                    let _ = SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: 订阅一次 WM_MOUSELEAVE 以在指针移出浮窗后清除悬停态
                unsafe {
                    if TrackMouseEvent(&mut tme).is_ok() {
                        state.tracking_leave = true;
                    }
                }
            }
            let pt = lparam_to_local(lparam);
            let (repaint, interactive) = state.delegate.on_mouse_move(pt);
            if interactive != state.over_interactive {
                state.over_interactive = interactive;
                let cur_id = if interactive { IDC_HAND } else { IDC_ARROW };
                // SAFETY: 立即刷新鼠标光标形态
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, cur_id) {
                        let _ = SetCursor(Some(cur));
                    }
                }
            }
            if repaint {
                state.present_layered(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            state.over_interactive = false;
            if state.delegate.on_mouse_leave() {
                state.present_layered(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // SAFETY: 捕获鼠标确保点击按下并移出后能正确配对抬起
            unsafe {
                let _ = SetCapture(hwnd);
            }
            let pt = lparam_to_local(lparam);
            if state.delegate.on_left_down(pt) {
                state.present_layered(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: 释放鼠标捕获
            unsafe {
                let _ = ReleaseCapture();
            }
            let pt = lparam_to_local(lparam);
            match state.delegate.on_left_up(pt) {
                ToolbarResponse::None => {}
                ToolbarResponse::Repaint => {
                    state.present_layered(hwnd);
                }
                ToolbarResponse::ResizeAndRepaint(bounds) => {
                    let w = bounds.width().max(1) as u32;
                    let h = bounds.height().max(1) as u32;
                    let size_changed = state.width != w || state.height != h;
                    state.origin_x = bounds.left;
                    state.origin_y = bounds.top;
                    if size_changed {
                        state.width = w;
                        state.height = h;
                        let _ = state.recreate_surface(w, h);
                    }
                    state.present_layered(hwnd);
                }
                ToolbarResponse::CloseToolbar => {
                    // SAFETY: 立即隐藏并销毁浮窗释放资源
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TOOLBAR_REPAINT => {
            state.present_layered(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: 销毁浮动工具栏窗口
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

fn lparam_to_local(lparam: LPARAM) -> DipPoint {
    let x = i32::from((lparam.0 & 0xFFFF) as i16) as f32;
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as i16) as f32;
    DipPoint::new(x, y)
}
