//! 无边框置顶桌面贴图（Pin）原生窗口宿主
//!
//! @description 为每张桌面贴图创建独立轻量的 WS_POPUP | WS_EX_TOPMOST | WS_EX_LAYERED 无边框窗口，
//!              支持代理委托（PinWindowDelegate）、Direct2D 缩放矩阵叠加矢量/马赛克标注实时渲染、
//!              动态光标切换、中英文文字输入转发与右键快捷菜单（含「显示工具栏」切换）
//! @author Ahxin
//! @date 2026-12-29

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;

use ergonkit_core::common::{ErgonError, ErgonResult, PhysicalPoint, PhysicalSize};
use ergonkit_core::screenshot::{AnnotationItem, BgraImage};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetCursorPos, GetWindowLongPtrW, GetWindowLongW, LoadCursorW, PostMessageW, RegisterClassExW,
    SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowLongW,
    SetWindowPos, ShowWindow, TrackPopupMenu, CS_DBLCLKS, GWL_EXSTYLE, GWLP_USERDATA, IDC_SIZEALL,
    LWA_ALPHA, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WHEEL_DELTA, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::Matrix3x2;

use super::overlay_host::{read_current_key_modifiers, KeyModifiers, OverlayCursor};
use super::raii::{as_pcwstr, to_wide_null, OwnedMenu};
use crate::graphics::{
    draw_annotation_item_on_rt, prompt_and_save_png, write_image_to_clipboard,
};

const CMD_PIN_TOGGLE_TOOLBAR: usize = 3100;
const CMD_PIN_COPY: usize = 3101;
const CMD_PIN_SAVE: usize = 3102;
const CMD_PIN_RESET_100: usize = 3103;
const CMD_PIN_OPACITY_100: usize = 3104;
const CMD_PIN_OPACITY_80: usize = 3105;
const CMD_PIN_OPACITY_50: usize = 3106;
const CMD_PIN_OPACITY_30: usize = 3107;
const CMD_PIN_CLICK_THROUGH: usize = 3108;
const CMD_PIN_CLOSE: usize = 3109;
const CMD_PIN_CLOSE_ALL: usize = 3110;

/// 贴图窗口消息处理响应
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinResponse {
    None,
    Repaint,
    ClosePin,
}

/// 贴图右键菜单命令（纯 Safe 映射）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinMenuCommand {
    ToggleToolbar,
    CopyImage,
    SavePng,
    ResetScale100,
    SetOpacity(u8),
    ToggleClickThrough,
    ClosePin,
    CloseAllPins,
}

/// 贴图右键菜单展示态快照
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinMenuState {
    pub toolbar_visible: bool,
    pub scale_percent: u32,
    pub opacity_percent: u8,
    pub click_through: bool,
}

/// 贴图窗口渲染上下文（封装底图/马赛克位图缓存、缩放矩阵与共享矢量标注渲染）
pub struct PinRenderContext<'a> {
    client_w: f32,
    client_h: f32,
    base_w: u32,
    base_h: u32,
    factory: &'a ID2D1Factory,
    dwrite: &'a IDWriteFactory,
    rt: &'a ID2D1HwndRenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    base_bitmap: &'a ID2D1Bitmap,
    mosaic_bitmap: &'a mut Option<(u64, ID2D1Bitmap)>,
}

impl PinRenderContext<'_> {
    /// 绘制当前帧贴图底图（或按版本号缓存的马赛克底图）、按缩放矩阵无损叠加标注与双层细边框
    pub fn draw_frame(
        &mut self,
        scale_percent: u32,
        click_through: bool,
        toolbar_visible: bool,
        mosaic_override: Option<(u64, &BgraImage)>,
        items: &[AnnotationItem],
        draft: Option<&AnnotationItem>,
    ) {
        let interp = if scale_percent >= 200 && scale_percent.is_multiple_of(100) {
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR
        };

        // 1. 按需维护马赛克底图缓存（无马赛克时立即释放位图内存）
        if let Some((rev, img)) = mosaic_override {
            let need_upload = self
                .mosaic_bitmap
                .as_ref()
                .is_none_or(|(cached_rev, _)| rev == u64::MAX || *cached_rev != rev);
            if need_upload {
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                // SAFETY: 按有效马赛克 BGRA 像素创建临时复用 Direct2D 位图
                let uploaded = unsafe {
                    self.rt.CreateBitmap(
                        D2D_SIZE_U {
                            width: img.width,
                            height: img.height,
                        },
                        Some(img.pixels.as_ptr().cast::<c_void>()),
                        img.stride(),
                        &props,
                    )
                };
                if let Ok(bmp) = uploaded {
                    *self.mosaic_bitmap = Some((rev, bmp));
                }
            }
        } else if self.mosaic_bitmap.is_some() {
            *self.mosaic_bitmap = None;
        }

        let active_bmp = self
            .mosaic_bitmap
            .as_ref()
            .map_or(self.base_bitmap, |(_, b)| b);

        let dst = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: self.client_w,
            bottom: self.client_h,
        };

        // SAFETY: 处于 BeginDraw / EndDraw 之间执行贴图与标注渲染
        unsafe {
            self.rt.DrawBitmap(active_bmp, Some(&dst), 1.0, interp, None);

            // 2. 通过 2D 缩放矩阵将原图 1:1 像素空间下的所有标注图元无损叠加至当前显示尺寸
            if !items.is_empty() || draft.is_some() {
                let sx = self.client_w / (self.base_w.max(1) as f32);
                let sy = self.client_h / (self.base_h.max(1) as f32);
                let scale_mat = Matrix3x2 {
                    m11: sx,
                    m12: 0.0,
                    m21: 0.0,
                    m22: sy,
                    m31: 0.0,
                    m32: 0.0,
                };
                self.rt.SetTransform(&scale_mat);
                let origin = PhysicalPoint::new(0, 0);
                for item in items {
                    draw_annotation_item_on_rt(
                        self.factory,
                        self.dwrite,
                        self.rt,
                        self.brush,
                        origin,
                        item,
                    );
                }
                if let Some(d) = draft {
                    draw_annotation_item_on_rt(
                        self.factory,
                        self.dwrite,
                        self.rt,
                        self.brush,
                        origin,
                        d,
                    );
                }
                let identity = Matrix3x2 {
                    m11: 1.0,
                    m12: 0.0,
                    m21: 0.0,
                    m22: 1.0,
                    m31: 0.0,
                    m32: 0.0,
                };
                self.rt.SetTransform(&identity);
            }

            // 3. 外圈深色 1px 描边 + 内圈强调色细边框（编辑态高亮，防纯白/纯黑贴图融进背景）
            self.brush.SetColor(&D2D1_COLOR_F {
                r: 0.08,
                g: 0.09,
                b: 0.11,
                a: 0.85,
            });
            self.rt.DrawRectangle(
                &D2D_RECT_F {
                    left: 0.5,
                    top: 0.5,
                    right: (self.client_w - 0.5).max(0.5),
                    bottom: (self.client_h - 0.5).max(0.5),
                },
                self.brush,
                1.0,
                None,
            );
            let inner_color = if click_through {
                D2D1_COLOR_F {
                    r: 0.30,
                    g: 0.76,
                    b: 1.0,
                    a: 0.45,
                }
            } else if toolbar_visible {
                D2D1_COLOR_F {
                    r: 0.30,
                    g: 0.78,
                    b: 1.0,
                    a: 0.98,
                }
            } else {
                D2D1_COLOR_F {
                    r: 0.30,
                    g: 0.76,
                    b: 1.0,
                    a: 0.80,
                }
            };
            self.brush.SetColor(&inner_color);
            self.rt.DrawRectangle(
                &D2D_RECT_F {
                    left: 1.5,
                    top: 1.5,
                    right: (self.client_w - 1.5).max(1.5),
                    bottom: (self.client_h - 1.5).max(1.5),
                },
                self.brush,
                1.0,
                None,
            );
        }
    }
}

/// 贴图窗口业务代理接口（完全 Safe，由 `ergonkit-features::screenshot::PinSession` 实现）
pub trait PinWindowDelegate {
    /// 只读访问原始底图供宿主创建初始 Direct2D 位图（零克隆）
    fn with_base_image(&self, f: &mut dyn FnMut(&BgraImage));
    fn initial_geometry(&self) -> (PhysicalPoint, PhysicalSize);
    fn on_attached(&mut self, handle: PinWindowHandle);
    fn on_paint(&mut self, ctx: &mut PinRenderContext<'_>);
    fn on_mouse_move(
        &mut self,
        client_pt: PhysicalPoint,
        screen_pt: PhysicalPoint,
    ) -> (PinResponse, OverlayCursor);
    fn on_left_down(&mut self, client_pt: PhysicalPoint, screen_pt: PhysicalPoint) -> PinResponse;
    fn on_left_up(&mut self, client_pt: PhysicalPoint, screen_pt: PhysicalPoint) -> PinResponse;
    fn on_left_double_click(&mut self, client_pt: PhysicalPoint) -> PinResponse;
    /// 返回 `(响应, 是否弹出原生右键菜单及菜单勾选快照)`
    fn on_right_up(&mut self) -> (PinResponse, Option<PinMenuState>);
    fn on_menu_command(&mut self, cmd: PinMenuCommand) -> PinResponse;
    fn on_mouse_wheel(
        &mut self,
        steps: i32,
        ctrl_down: bool,
        screen_pt: PhysicalPoint,
    ) -> PinResponse;
    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> PinResponse;
    fn on_char(&mut self, ch: char) -> PinResponse;
    /// 外部请求（如托盘一键解除全部穿透）同步变更鼠标穿透状态
    fn on_external_click_through_changed(&mut self, enabled: bool);
    fn on_destroyed(&mut self);
}

/// 存活桌面贴图句柄包装
#[derive(Clone, Copy, Debug)]
pub struct PinWindowHandle {
    pub id: u64,
    hwnd: HWND,
}

impl PinWindowHandle {
    /// 获取原始窗口句柄（供独立浮动工具栏绑定 Owner Z-order）
    pub fn raw_hwnd(self) -> isize {
        self.hwnd.0 as isize
    }

    /// 同步移动并缩放贴图窗口
    pub fn set_geometry(self, origin: PhysicalPoint, size: PhysicalSize) {
        // SAFETY: 同步调整无边框贴图窗位置与物理尺寸
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                origin.x,
                origin.y,
                size.width as i32,
                size.height as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 仅移动贴图窗口位置（拖拽高频零尺寸变更路径）
    pub fn set_position(self, origin: PhysicalPoint) {
        // SAFETY: 按屏幕绝对位移丝滑移动无边框贴图窗
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                origin.x,
                origin.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 硬件分层窗口 Alpha 调节（零重绘开销）
    pub fn set_opacity_alpha(self, alpha: u8) {
        // SAFETY: 更新 WS_EX_LAYERED 全局 Alpha
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }
    }

    /// 动态开启或解除该贴图的鼠标穿透（`WS_EX_TRANSPARENT`）
    pub fn set_click_through(self, enabled: bool) {
        // SAFETY: 修改扩展样式并通知窗口管理器刷新命中策略
        unsafe {
            let cur = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            let next = if enabled {
                cur | WS_EX_TRANSPARENT.0
            } else {
                cur & !WS_EX_TRANSPARENT.0
            };
            let _ = SetWindowLongW(self.hwnd, GWL_EXSTYLE, next as i32);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 外部强制设置鼠标穿透并同步通知代理收起关联工具栏
    pub fn set_click_through_and_notify(self, enabled: bool) {
        self.set_click_through(enabled);
        // SAFETY: 主线程读取窗口关联状态并通知代理同步状态
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut PinWindowInner;
            if !ptr.is_null() {
                (*ptr).delegate.on_external_click_through_changed(enabled);
            }
        }
    }

    /// 激活贴图窗口并获取键盘焦点（供开启工具栏、文字输入与 Ctrl+Z/Y 使用）
    pub fn focus(self) {
        // SAFETY: 前置并授予键盘焦点
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// 请求重绘贴图窗口
    pub fn repaint(self) {
        // SAFETY: 标记窗口客户区失效触发 WM_PAINT
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 将合成图像以 `CF_DIBV5` + `PNG` 双格式写入系统剪贴板
    pub fn copy_image_to_clipboard(self, image: &BgraImage) -> ErgonResult<()> {
        write_image_to_clipboard(Some(self.hwnd), image)
    }

    /// 弹出原生另存为对话框并将合成图像编码为 PNG 落盘
    pub fn prompt_save_png(
        self,
        default_filename: &str,
        image: &BgraImage,
    ) -> ErgonResult<Option<PathBuf>> {
        prompt_and_save_png(Some(self.hwnd), default_filename, image)
    }

    /// 异步关闭销毁该贴图窗口
    pub fn close(self) {
        // SAFETY: 投递 WM_CLOSE 走完整销毁回收链路
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

struct PinWindowInner {
    base_size: (u32, u32),
    d2d_factory: Option<ID2D1Factory>,
    dwrite: Option<IDWriteFactory>,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    base_bitmap: Option<ID2D1Bitmap>,
    mosaic_bitmap: Option<(u64, ID2D1Bitmap)>,
    current_cursor: OverlayCursor,
    delegate: Box<dyn PinWindowDelegate>,
}

/// 创建无边框置顶桌面悬浮贴图窗口（代理驱动，零业务耦合）
pub fn create_pin_window(
    pin_id: u64,
    delegate: Box<dyn PinWindowDelegate>,
) -> ErgonResult<PinWindowHandle> {
    let class_name = to_wide_null("Ergonkit.DesktopPinWindow");
    // SAFETY: 获取当前 EXE 模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    // SAFETY: 加载四向移动光标直观提示可拖拽
    let move_cursor = unsafe { LoadCursorW(None, IDC_SIZEALL) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(pin_wnd_proc),
        hInstance: hinstance.into(),
        hCursor: move_cursor,
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册贴图窗口类
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let (origin, sz) = delegate.initial_geometry();
    let mut base_size = (1u32, 1u32);
    delegate.with_base_image(&mut |img| {
        base_size = (img.width, img.height);
    });

    let inner = Box::new(PinWindowInner {
        base_size,
        d2d_factory: None,
        dwrite: None,
        rt: None,
        brush: None,
        base_bitmap: None,
        mosaic_bitmap: None,
        current_cursor: OverlayCursor::SizeAll,
        delegate,
    });
    let inner_ptr = Box::into_raw(inner);

    let wtitle = to_wide_null("ErgonkitPin");
    // SAFETY: 创建无边框置顶分层工具窗（不抢占任务栏图标）
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            WS_POPUP | WS_VISIBLE,
            origin.x,
            origin.y,
            sz.width as i32,
            sz.height as i32,
            None,
            None,
            Some(hinstance.into()),
            Some(inner_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: 创建失败立即回收内存
            unsafe {
                let _ = Box::from_raw(inner_ptr);
            }
            return Err(ErgonError::platform(
                "CreateWindowExW(Pin)",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    };

    let handle = PinWindowHandle { id: pin_id, hwnd };
    let init_res: ErgonResult<()> = (|| {
        // SAFETY: 设置初始 100% 不透明度并上传贴图单张位图到轻量软件 Direct2D 目标
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let state = &mut *inner_ptr;

            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| ErgonError::Graphics(format!("Pin D2D 工厂失败: {e}")))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| ErgonError::Graphics(format!("Pin DirectWrite 失败: {e}")))?;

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
                    width: sz.width,
                    height: sz.height,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
                .map_err(|e| ErgonError::Graphics(format!("Pin RenderTarget 失败: {e}")))?;

            let brush = rt
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.30,
                        g: 0.76,
                        b: 1.0,
                        a: 0.9,
                    },
                    None,
                )
                .map_err(|e| ErgonError::Graphics(format!("Pin Brush 失败: {e}")))?;

            let bmp_props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let mut bmp_res: Option<ErgonResult<ID2D1Bitmap>> = None;
            state.delegate.with_base_image(&mut |img| {
                bmp_res = Some(
                    rt.CreateBitmap(
                        D2D_SIZE_U {
                            width: img.width,
                            height: img.height,
                        },
                        Some(img.pixels.as_ptr().cast::<c_void>()),
                        img.stride(),
                        &bmp_props,
                    )
                    .map_err(|e| ErgonError::Graphics(format!("Pin Bitmap 失败: {e}"))),
                );
            });
            let bmp =
                bmp_res.ok_or_else(|| ErgonError::Graphics(String::from("Pin 底图未提供")))??;

            state.d2d_factory = Some(factory);
            state.dwrite = Some(dwrite);
            state.rt = Some(rt);
            state.brush = Some(brush);
            state.base_bitmap = Some(bmp);
            state.delegate.on_attached(handle);

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    })();

    if let Err(e) = init_res {
        // SAFETY: 初始化异常时销毁贴图窗口
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(e);
    }

    Ok(handle)
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: 存入状态指针
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return LRESULT(1);
    }

    // SAFETY: 读取状态指针
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PinWindowInner;
    if ptr.is_null() {
        // SAFETY: 默认消息处理
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_DESTROY {
        // SAFETY: 先解绑指针、彻底释放贴图位图与渲染器，再通知代理收起关联工具栏并更新管理器活跃表
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            boxed.mosaic_bitmap = None;
            boxed.base_bitmap = None;
            boxed.brush = None;
            boxed.rt = None;
            boxed.dwrite = None;
            boxed.d2d_factory = None;
            boxed.delegate.on_destroyed();
        }
        return LRESULT(0);
    }

    // SAFETY: 单线程有效借用
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            // SAFETY: 按当前是否处于标注绘制态动态切换系统标准指针
            unsafe {
                if let Ok(cur) = LoadCursorW(None, state.current_cursor.resource_id()) {
                    let _ = SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_SIZE => {
            let w = ((lparam.0 & 0xFFFF) as u32).max(1);
            let h = (((lparam.0 >> 16) & 0xFFFF) as u32).max(1);
            if let Some(rt) = state.rt.as_ref() {
                // SAFETY: 同步调整贴图渲染缓冲尺寸
                unsafe {
                    let _ = rt.Resize(&D2D_SIZE_U {
                        width: w,
                        height: h,
                    });
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut screen = POINT::default();
            // SAFETY: 前置获焦并捕获鼠标确保拖拽移出窗口边界仍可收到抬起消息
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                let _ = SetCapture(hwnd);
                let _ = GetCursorPos(&mut screen);
            }
            let client = lparam_to_client(lparam);
            let resp = state
                .delegate
                .on_left_down(client, PhysicalPoint::new(screen.x, screen.y));
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut screen = POINT::default();
            // SAFETY: 读取屏幕物理坐标供窗口无漂移拖拽
            unsafe {
                let _ = GetCursorPos(&mut screen);
            }
            let client = lparam_to_client(lparam);
            let (resp, cursor) = state
                .delegate
                .on_mouse_move(client, PhysicalPoint::new(screen.x, screen.y));
            if cursor != state.current_cursor {
                state.current_cursor = cursor;
                // SAFETY: 立即切换鼠标光标形态
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, cursor.resource_id()) {
                        let _ = SetCursor(Some(cur));
                    }
                }
            }
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: 释放鼠标捕获
            unsafe {
                let _ = ReleaseCapture();
            }
            let mut screen = POINT::default();
            // SAFETY: 读取屏幕物理坐标
            unsafe {
                let _ = GetCursorPos(&mut screen);
            }
            let client = lparam_to_client(lparam);
            let resp = state
                .delegate
                .on_left_up(client, PhysicalPoint::new(screen.x, screen.y));
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let client = lparam_to_client(lparam);
            let resp = state.delegate.on_left_double_click(client);
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (resp, menu_opt) = state.delegate.on_right_up();
            apply_pin_response(hwnd, resp);
            if let Some(menu_state) = menu_opt {
                show_pin_context_menu(hwnd, menu_state);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let raw_delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let steps = (i32::from(raw_delta) / (WHEEL_DELTA as i32)).clamp(-5, 5);
            let step_val = if steps == 0 {
                if raw_delta > 0 { 1 } else { -1 }
            } else {
                steps
            };
            // SAFETY: 检测 Ctrl 状态与当前鼠标屏幕坐标
            let (ctrl_down, screen) = unsafe {
                let ctrl = (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0;
                let mut cur = POINT::default();
                let _ = GetCursorPos(&mut cur);
                (ctrl, PhysicalPoint::new(cur.x, cur.y))
            };
            let resp = state.delegate.on_mouse_wheel(step_val, ctrl_down, screen);
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let mods = read_current_key_modifiers();
            let resp = state.delegate.on_key_down(vk, mods);
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                let resp = state.delegate.on_char(ch);
                apply_pin_response(hwnd, resp);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(cmd) = decode_pin_menu_command(wparam.0 & 0xFFFF) {
                let resp = state.delegate.on_menu_command(cmd);
                apply_pin_response(hwnd, resp);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint / EndPaint 配对渲染底图、标注与双层细边框
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(1) as f32;
                let h = (rc.bottom - rc.top).max(1) as f32;

                if let (
                    Some(factory),
                    Some(dwrite),
                    Some(rt),
                    Some(brush),
                    Some(base_bitmap),
                ) = (
                    state.d2d_factory.as_ref(),
                    state.dwrite.as_ref(),
                    state.rt.as_ref(),
                    state.brush.as_ref(),
                    state.base_bitmap.as_ref(),
                ) {
                    rt.BeginDraw();
                    {
                        let mut ctx = PinRenderContext {
                            client_w: w,
                            client_h: h,
                            base_w: state.base_size.0,
                            base_h: state.base_size.1,
                            factory,
                            dwrite,
                            rt,
                            brush,
                            base_bitmap,
                            mosaic_bitmap: &mut state.mosaic_bitmap,
                        };
                        state.delegate.on_paint(&mut ctx);
                    }
                    let _ = rt.EndDraw(None, None);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: 销毁贴图窗
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => {
            // SAFETY: 默认消息转发
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn lparam_to_client(lparam: LPARAM) -> PhysicalPoint {
    PhysicalPoint::new(
        i32::from((lparam.0 & 0xFFFF) as i16),
        i32::from(((lparam.0 >> 16) & 0xFFFF) as i16),
    )
}

fn apply_pin_response(hwnd: HWND, resp: PinResponse) {
    match resp {
        PinResponse::None => {}
        PinResponse::Repaint => {
            // SAFETY: 标记脏区重绘贴图
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        PinResponse::ClosePin => {
            // SAFETY: 销毁当前贴图窗口
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn decode_pin_menu_command(raw: usize) -> Option<PinMenuCommand> {
    match raw {
        CMD_PIN_TOGGLE_TOOLBAR => Some(PinMenuCommand::ToggleToolbar),
        CMD_PIN_COPY => Some(PinMenuCommand::CopyImage),
        CMD_PIN_SAVE => Some(PinMenuCommand::SavePng),
        CMD_PIN_RESET_100 => Some(PinMenuCommand::ResetScale100),
        CMD_PIN_OPACITY_100 => Some(PinMenuCommand::SetOpacity(100)),
        CMD_PIN_OPACITY_80 => Some(PinMenuCommand::SetOpacity(80)),
        CMD_PIN_OPACITY_50 => Some(PinMenuCommand::SetOpacity(50)),
        CMD_PIN_OPACITY_30 => Some(PinMenuCommand::SetOpacity(30)),
        CMD_PIN_CLICK_THROUGH => Some(PinMenuCommand::ToggleClickThrough),
        CMD_PIN_CLOSE => Some(PinMenuCommand::ClosePin),
        CMD_PIN_CLOSE_ALL => Some(PinMenuCommand::CloseAllPins),
        _ => None,
    }
}

fn show_pin_context_menu(hwnd: HWND, state: PinMenuState) {
    // SAFETY: 创建临时右键快捷菜单，由 OwnedMenu 自动销毁
    let Ok(raw_menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let Some(menu) = OwnedMenu::new(raw_menu) else {
        return;
    };

    let tb_flag = MF_STRING
        | if state.toolbar_visible {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
    append_item(&menu, tb_flag, CMD_PIN_TOGGLE_TOOLBAR, "显示工具栏");
    append_sep(&menu);

    append_item(&menu, MF_STRING, CMD_PIN_COPY, "复制图像 (Ctrl+C)");
    append_item(&menu, MF_STRING, CMD_PIN_SAVE, "另存为 PNG... (Ctrl+S)");
    append_sep(&menu);

    let zoom_label = format!("重置 100% 原始尺寸（当前 {}%）", state.scale_percent);
    append_item(&menu, MF_STRING, CMD_PIN_RESET_100, &zoom_label);

    for (pct, cmd) in [
        (100u8, CMD_PIN_OPACITY_100),
        (80, CMD_PIN_OPACITY_80),
        (50, CMD_PIN_OPACITY_50),
        (30, CMD_PIN_OPACITY_30),
    ] {
        let flag = MF_STRING
            | if state.opacity_percent == pct {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        append_item(&menu, flag, cmd, &format!("不透明度 {pct}%"));
    }

    append_sep(&menu);
    let ct_flag = MF_STRING
        | if state.click_through {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
    append_item(
        &menu,
        ct_flag,
        CMD_PIN_CLICK_THROUGH,
        "开启鼠标穿透（可从托盘菜单恢复）",
    );
    append_sep(&menu);
    append_item(&menu, MF_STRING, CMD_PIN_CLOSE, "关闭贴图 (双击 / Esc)");
    append_item(&menu, MF_STRING, CMD_PIN_CLOSE_ALL, "关闭全部桌面贴图");

    let mut pt = POINT::default();
    // SAFETY: 在光标处弹出贴图操作菜单
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu.raw(),
            TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn append_item(
    menu: &OwnedMenu,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    label: &str,
) {
    let w = to_wide_null(label);
    // SAFETY: menu 为有效弹出菜单句柄
    unsafe {
        let _ = AppendMenuW(menu.raw(), flags, id, as_pcwstr(&w));
    }
}

fn append_sep(menu: &OwnedMenu) {
    // SAFETY: 添加菜单分隔线
    unsafe {
        let _ = AppendMenuW(menu.raw(), MF_SEPARATOR, 0, PCWSTR::null());
    }
}
