//! 无边框置顶桌面贴图（Pin）原生窗口宿主
//!
//! @description 为每张桌面贴图创建独立无边框置顶窗，采用硬件优先 Direct2D（自动降级软件）+ 全程 LINEAR 平滑采样、
//!              动态按需 WS_EX_LAYERED、左上角锚点原子无撕裂缩放、左上角纯百分比缩放角标、按需 16ms 动画定时器及四分区二级右键菜单
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{forget, size_of};
use std::path::PathBuf;
use std::rc::Rc;

use ergonkit_core::common::{
    ErgonError, ErgonResult, LocaleCatalog, PhysicalPoint, PhysicalRect, PhysicalSize, TextKey,
};
use ergonkit_core::screenshot::{AnnotationItem, BgraImage};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMNCRP_ENABLED, DWMWA_BORDER_COLOR,
    DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, RedrawWindow, PAINTSTRUCT, RDW_INVALIDATE, RDW_NOERASE,
    RDW_UPDATENOW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetCursorPos, GetWindowLongPtrW, GetWindowLongW, KillTimer, LoadCursorW, PostMessageW,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer,
    SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow, TrackPopupMenu, CS_DBLCLKS,
    GWL_EXSTYLE, GWLP_USERDATA, HTCLIENT, IDC_ARROW, LWA_ALPHA, MF_CHECKED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WHEEL_DELTA, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCCREATE, WM_NCHITTEST, WM_NULL, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
};
use windows_numerics::{Matrix3x2, Vector2};

use super::overlay_host::{read_current_key_modifiers, KeyModifiers, OverlayCursor};
use super::raii::{as_pcwstr, to_wide_null, OwnedMenu};
use crate::graphics::d2d::TextFormatCache;
use crate::graphics::{
    draw_annotation_item_on_rt, prompt_and_save_png, write_image_to_clipboard, ColorRgba,
    FontWeight, TextAlign, TextStyle,
};

const PIN_HUD_TIMER_ID: usize = 9101;

// 区域 1：复制 / 另存为
const CMD_PIN_COPY: usize = 3101;
const CMD_PIN_SAVE: usize = 3102;
// 区域 2：工具栏 / 轮廓 / 缩放 / 透明度
const CMD_PIN_TOGGLE_TOOLBAR: usize = 3110;
const CMD_PIN_TOGGLE_BORDER: usize = 3111;
const CMD_PIN_SCALE_33: usize = 3120;
const CMD_PIN_SCALE_50: usize = 3121;
const CMD_PIN_SCALE_100: usize = 3122;
const CMD_PIN_SCALE_200: usize = 3123;
const CMD_PIN_SCALE_RESET: usize = 3124;
const CMD_PIN_OPACITY_33: usize = 3130;
const CMD_PIN_OPACITY_66: usize = 3131;
const CMD_PIN_OPACITY_100: usize = 3132;
const CMD_PIN_OPACITY_RESET: usize = 3133;
// 区域 3：关闭 / 销毁
const CMD_PIN_CLOSE: usize = 3140;
const CMD_PIN_DESTROY: usize = 3141;

/// 贴图窗口消息处理响应
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinResponse {
    None,
    Repaint,
    /// 销毁当前贴图 HWND（关闭暂存或彻底销毁均由代理在返回前完成状态分流）
    CloseWindow,
}

/// 贴图四分区右键菜单命令（纯 Safe 映射，已彻底移除鼠标穿透）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinMenuCommand {
    CopyImage,
    SavePng,
    ToggleToolbar,
    ToggleBorder,
    SetScalePercent(u32),
    ResetScale,
    SetOpacityPercent(u8),
    ResetOpacity,
    ClosePin,
    DestroyPin,
}

/// 贴图四分区右键菜单展示态与图片基本信息快照
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinMenuState {
    pub toolbar_visible: bool,
    pub show_border: bool,
    pub scale_percent: u32,
    pub opacity_percent: u8,
    pub base_width: u32,
    pub base_height: u32,
    pub current_width: u32,
    pub current_height: u32,
    pub origin: PhysicalPoint,
    pub annotation_count: usize,
    pub base_memory_bytes: usize,
}

/// 贴图窗口渲染上下文（硬件优先 Direct2D + 全程 LINEAR 平滑采样 + 左上角纯百分比 HUD）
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
    text_formats: &'a mut TextFormatCache,
}

impl PinRenderContext<'_> {
    /// 绘制视口裁剪后的贴图底图（全程 LINEAR 硬件平滑采样 + 亚像素 UV 裁剪，彻底根治 500% 放大内存飙升与拖入加载撕裂）、
    /// 无损矢量标注、真实边界轮廓线及可视区左上角纯百分比缩放 HUD
    #[allow(clippy::too_many_arguments)]
    pub fn draw_frame(
        &mut self,
        logical_rect: PhysicalRect,
        viewport_rect: PhysicalRect,
        show_border: bool,
        toolbar_visible: bool,
        zoom_hud: Option<(u32, f32)>,
        mosaic_override: Option<(u64, &BgraImage)>,
        items: &[AnnotationItem],
        draft: Option<&AnnotationItem>,
    ) {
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

        let logical_w = (logical_rect.width().max(1)) as f32;
        let logical_h = (logical_rect.height().max(1)) as f32;
        let off_x = (viewport_rect.left - logical_rect.left) as f32;
        let off_y = (viewport_rect.top - logical_rect.top) as f32;
        let base_w = self.base_w.max(1) as f32;
        let base_h = self.base_h.max(1) as f32;

        // 视口 UV 亚像素精准裁切：无论逻辑放大到 500% 多大，仅对当前屏幕可见区域执行一次硬件 LINEAR 采样
        let src = D2D_RECT_F {
            left: (off_x * base_w / logical_w).clamp(0.0, base_w),
            top: (off_y * base_h / logical_h).clamp(0.0, base_h),
            right: ((off_x + self.client_w) * base_w / logical_w).clamp(0.0, base_w),
            bottom: ((off_y + self.client_h) * base_h / logical_h).clamp(0.0, base_h),
        };
        let dst = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: self.client_w,
            bottom: self.client_h,
        };

        // SAFETY: 处于 BeginDraw / EndDraw 之间执行视口裁剪采样、标注叠加、真实轮廓与 HUD 绘制
        unsafe {
            self.rt.DrawBitmap(
                active_bmp,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&src),
            );

            // 2. 通过 2D 缩放 + 视口平移矩阵将原图 1:1 像素空间下的标注图元精确叠加至视口
            if !items.is_empty() || draft.is_some() {
                let sx = logical_w / base_w;
                let sy = logical_h / base_h;
                let scale_mat = Matrix3x2 {
                    m11: sx,
                    m12: 0.0,
                    m21: 0.0,
                    m22: sy,
                    m31: -off_x,
                    m32: -off_y,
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

            // 3. Snipaste 风格玻璃逆光边缘（按真实逻辑边界绘制，离屏边自动硬件裁切，复用单画刷严格 +0 KB 内存）
            if show_border {
                let bx0 = -off_x;
                let by0 = -off_y;
                let bx1 = bx0 + logical_w;
                let by1 = by0 + logical_h;
                // 外层 1px 低透明暗底（在白色文档/浅色界面上防融边）
                self.brush.SetColor(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.45,
                });
                self.rt.DrawRectangle(
                    &D2D_RECT_F {
                        left: bx0 + 0.5,
                        top: by0 + 0.5,
                        right: (bx1 - 0.5).max(bx0 + 0.5),
                        bottom: (by1 - 0.5).max(by0 + 0.5),
                    },
                    self.brush,
                    1.0,
                    None,
                );
                let in_l = bx0 + 1.5;
                let in_t = by0 + 1.5;
                let in_r = (bx1 - 1.5).max(in_l);
                let in_b = (by1 - 1.5).max(in_t);
                if toolbar_visible {
                    // 工具栏编辑态：天蓝高亮内边清晰提示当前处于标注模式
                    self.brush.SetColor(&D2D1_COLOR_F {
                        r: 0.30,
                        g: 0.76,
                        b: 1.0,
                        a: 0.88,
                    });
                    self.rt.DrawRectangle(
                        &D2D_RECT_F {
                            left: in_l,
                            top: in_t,
                            right: in_r,
                            bottom: in_b,
                        },
                        self.brush,
                        1.0,
                        None,
                    );
                } else {
                    // 常规浏览态：顶/左微亮 + 底/右柔和的双阶玻璃逆光边缘（暗底通透立体、绝不抢图像主体）
                    self.brush.SetColor(&D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.62,
                    });
                    self.rt.DrawLine(
                        Vector2::new(in_l - 0.5, in_t),
                        Vector2::new(in_r + 0.5, in_t),
                        self.brush,
                        1.0,
                        None,
                    );
                    self.rt.DrawLine(
                        Vector2::new(in_l, in_t + 0.5),
                        Vector2::new(in_l, in_b + 0.5),
                        self.brush,
                        1.0,
                        None,
                    );
                    self.brush.SetColor(&D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.30,
                    });
                    self.rt.DrawLine(
                        Vector2::new(in_l + 0.5, in_b),
                        Vector2::new(in_r + 0.5, in_b),
                        self.brush,
                        1.0,
                        None,
                    );
                    self.rt.DrawLine(
                        Vector2::new(in_r, in_t + 0.5),
                        Vector2::new(in_r, in_b - 0.5),
                        self.brush,
                        1.0,
                        None,
                    );
                }
            }

            // 4. 可视区左上角缩放比例纯百分比 HUD（放大超屏时亦始终清晰可见，不写入复制/保存导出图）
            if let Some((pct, alpha)) = zoom_hud {
                if alpha > 0.01 && self.client_w >= 36.0 && self.client_h >= 22.0 {
                    let compact = self.client_w < 78.0 || self.client_h < 40.0;
                    let margin = if compact { 4.0 } else { 8.0 };
                    let pill_w = if compact {
                        (self.client_w - margin * 2.0).clamp(32.0, 48.0)
                    } else if pct >= 100 {
                        54.0
                    } else {
                        48.0
                    };
                    let pill_h = if compact {
                        (self.client_h - margin * 2.0).clamp(16.0, 20.0)
                    } else {
                        24.0
                    };
                    let pill_rect = D2D_RECT_F {
                        left: margin,
                        top: margin,
                        right: (margin + pill_w).min(self.client_w - 2.0),
                        bottom: (margin + pill_h).min(self.client_h - 2.0),
                    };
                    let radius = if compact { 4.0 } else { 5.5 };
                    let rr = D2D1_ROUNDED_RECT {
                        rect: pill_rect,
                        radiusX: radius,
                        radiusY: radius,
                    };

                    self.brush.SetColor(&D2D1_COLOR_F {
                        r: 0.07,
                        g: 0.08,
                        b: 0.10,
                        a: 0.84 * alpha,
                    });
                    self.rt.FillRoundedRectangle(&rr, self.brush);

                    self.brush.SetColor(&D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.18 * alpha,
                    });
                    self.rt.DrawRoundedRectangle(&rr, self.brush, 1.0, None);

                    let label = format!("{pct}%");
                    let style = TextStyle {
                        size_dip: if compact { 10.0 } else { 12.0 },
                        weight: FontWeight::SemiBold,
                        align: TextAlign::Center,
                        vcenter: true,
                        wrap: false,
                        color: ColorRgba::from_rgb_u8(245, 247, 250, alpha),
                    };
                    if let Some(fmt) = self.text_formats.get_or_create(self.dwrite, style) {
                        self.brush.SetColor(&style.color.to_d2d());
                        let utf16 = self.text_formats.encode_utf16(&label);
                        self.rt.DrawText(
                            utf16,
                            &fmt,
                            &pill_rect,
                            self.brush,
                            Default::default(),
                            Default::default(),
                        );
                    }
                }
            }
        }
    }
}

/// 贴图窗口业务代理接口（完全 Safe，由 `ergonkit-features::screenshot::pin_session` 实现）
pub trait PinWindowDelegate {
    /// 只读访问原始底图供宿主创建初始/设备重建后的 Direct2D 位图（零克隆）
    fn with_base_image(&self, f: &mut dyn FnMut(&BgraImage));
    fn initial_geometry(&self) -> (PhysicalPoint, PhysicalSize, u8);
    fn on_attached(&mut self, handle: PinWindowHandle);
    fn on_paint(&mut self, ctx: &mut PinRenderContext<'_>);
    fn on_timer(&mut self) -> PinResponse;
    fn on_mouse_move(
        &mut self,
        client_pt: PhysicalPoint,
        screen_pt: PhysicalPoint,
    ) -> (PinResponse, OverlayCursor);
    fn on_left_down(&mut self, client_pt: PhysicalPoint, screen_pt: PhysicalPoint) -> PinResponse;
    fn on_left_up(&mut self, client_pt: PhysicalPoint, screen_pt: PhysicalPoint) -> PinResponse;
    fn on_left_double_click(&mut self, client_pt: PhysicalPoint) -> PinResponse;
    /// 鼠标中键按下（用于一键重置缩放率至 100%）
    fn on_middle_down(&mut self) -> PinResponse;
    /// 返回 `(响应, 是否弹出四分区原生右键菜单及菜单快照)`
    fn on_right_up(&mut self) -> (PinResponse, Option<PinMenuState>);
    fn on_menu_command(&mut self, cmd: PinMenuCommand) -> PinResponse;
    fn on_mouse_wheel(&mut self, steps: i32, ctrl_down: bool) -> PinResponse;
    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> PinResponse;
    fn on_char(&mut self, ch: char) -> PinResponse;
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

    /// 锁定左上角锚点并同帧原子更新尺寸与重绘（根治「先放宽再放高」异步撕裂感）
    pub fn set_size_top_left_atomic(self, size: PhysicalSize) {
        // SAFETY: SWP_NOMOVE 锁定左上角纹丝不动，SWP_NOREDRAW + 紧随 RedrawWindow(RDW_UPDATENOW) 同帧原子提交
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                size.width as i32,
                size.height as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW,
            );
            let _ = RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
            );
        }
    }

    /// 同步原子更新位置与尺寸（用于缩小触发多屏防消失自动归位至屏幕左上角时单帧无撕裂到位）
    pub fn set_geometry_atomic(self, origin: PhysicalPoint, size: PhysicalSize) {
        // SAFETY: SWP_NOREDRAW + 紧随 RedrawWindow(RDW_UPDATENOW) 在单帧内原子完成归位、缩放与绘制
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                origin.x,
                origin.y,
                size.width as i32,
                size.height as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW,
            );
            let _ = RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
            );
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

    /// 动态按需挂载或剥离 `WS_EX_LAYERED` 并设置不透明度（100% 不透明时不保留冗余 DWM 分层重定向位图）
    pub fn set_opacity(self, opacity_percent: u8, alpha: u8) {
        // SAFETY: 根据是否半透明动态管理 WS_EX_LAYERED 与 LWA_ALPHA
        unsafe {
            let cur = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            let has_layered = (cur & WS_EX_LAYERED.0) != 0;
            if opacity_percent < 100 {
                if !has_layered {
                    let _ = SetWindowLongW(
                        self.hwnd,
                        GWL_EXSTYLE,
                        (cur | WS_EX_LAYERED.0) as i32,
                    );
                }
                let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
            } else if has_layered {
                let _ = SetWindowLongW(
                    self.hwnd,
                    GWL_EXSTYLE,
                    (cur & !WS_EX_LAYERED.0) as i32,
                );
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                let _ = RedrawWindow(
                    Some(self.hwnd),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
                );
            }
        }
    }

    /// 按需启停左上角百分比 HUD 定时器（停留期单次长间隔唤醒，仅淡出期 16ms 刷新，结束立即 KillTimer 归零 CPU）
    pub fn set_hud_timer(self, interval_ms: Option<u32>) {
        // SAFETY: 定时器绑定至当前存活窗口，WM_DESTROY 自动清理
        unsafe {
            match interval_ms {
                Some(ms) => {
                    let _ = SetTimer(Some(self.hwnd), PIN_HUD_TIMER_ID, ms.max(16), None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), PIN_HUD_TIMER_ID);
                }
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

    /// 同步零延迟立刻重绘贴图视口（用于视口尺寸未变时的 500% 缩放/丝滑平移，零 SetWindowPos 与零表面重分配）
    pub fn repaint_now(self) {
        // SAFETY: 同步刷新当前客户区，配合视口 UV 平移实现 < 0.5ms 零撕裂平移与缩放
        unsafe {
            let _ = RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
            );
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
    rt_size: (u32, u32),
    d2d_factory: Option<ID2D1Factory>,
    dwrite: Option<IDWriteFactory>,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    base_bitmap: Option<ID2D1Bitmap>,
    mosaic_bitmap: Option<(u64, ID2D1Bitmap)>,
    text_formats: TextFormatCache,
    current_cursor: OverlayCursor,
    locale: Rc<RefCell<LocaleCatalog>>,
    delegate: Box<dyn PinWindowDelegate>,
}

impl PinWindowInner {
    /// 创建或重建硬件优先 Direct2D 渲染目标并上传底图（兼顾设备丢失 D2DERR_RECREATE_TARGET 自愈）
    fn init_render_resources(&mut self, hwnd: HWND, pixel_w: u32, pixel_h: u32) -> ErgonResult<()> {
        // SAFETY: 在主 UI 线程创建单线程 Direct2D/DirectWrite 与硬件优先渲染目标
        unsafe {
            let factory: ID2D1Factory = match self.d2d_factory.clone() {
                Some(f) => f,
                None => D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| ErgonError::Graphics(format!("Pin D2D 工厂失败: {e}")))?,
            };
            let dwrite: IDWriteFactory = match self.dwrite.clone() {
                Some(dw) => dw,
                None => DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                    .map_err(|e| ErgonError::Graphics(format!("Pin DirectWrite 失败: {e}")))?,
            };

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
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
                    width: pixel_w.max(1),
                    height: pixel_h.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let rt = factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
                .map_err(|e| ErgonError::Graphics(format!("Pin RenderTarget 失败: {e}")))?;

            let brush = rt
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.30,
                        g: 0.78,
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
            self.delegate.with_base_image(&mut |img| {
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

            self.rt_size = (pixel_w.max(1), pixel_h.max(1));
            self.d2d_factory = Some(factory);
            self.dwrite = Some(dwrite);
            self.rt = Some(rt);
            self.brush = Some(brush);
            self.base_bitmap = Some(bmp);
            self.mosaic_bitmap = None;
        }
        Ok(())
    }
}

/// 创建无边框置顶桌面悬浮贴图窗口（默认不挂冗余 WS_EX_LAYERED，仅半透明时按需启用）
pub fn create_pin_window(
    pin_id: u64,
    locale: Rc<RefCell<LocaleCatalog>>,
    delegate: Box<dyn PinWindowDelegate>,
) -> ErgonResult<PinWindowHandle> {
    let class_name = to_wide_null("Ergonkit.DesktopPinWindow");
    // SAFETY: 获取当前 EXE 模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    // SAFETY: 加载标准箭头指针，与 Snipaste 一致呈现轻量自然交互感
    let arrow_cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(pin_wnd_proc),
        hInstance: hinstance.into(),
        hCursor: arrow_cursor,
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册贴图窗口类
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let (origin, sz, initial_opacity) = delegate.initial_geometry();
    let mut base_size = (1u32, 1u32);
    delegate.with_base_image(&mut |img| {
        base_size = (img.width, img.height);
    });

    let inner = Box::new(PinWindowInner {
        base_size,
        rt_size: (sz.width.max(1), sz.height.max(1)),
        d2d_factory: None,
        dwrite: None,
        rt: None,
        brush: None,
        base_bitmap: None,
        mosaic_bitmap: None,
        text_formats: TextFormatCache::new(),
        current_cursor: OverlayCursor::Arrow,
        locale,
        delegate,
    });
    let inner_ptr = Box::into_raw(inner);

    let ex_style = if initial_opacity < 100 {
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED
    } else {
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW
    };

    let wtitle = to_wide_null("ErgonkitPin");
    // SAFETY: 创建无边框置顶工具窗；配合 WS_THICKFRAME + WM_NCCALCSIZE(0) + DWM 阴影由系统 GPU 合成（进程内存 +0 KB）
    let created = unsafe {
        CreateWindowExW(
            ex_style,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            WS_POPUP | WS_THICKFRAME | WS_VISIBLE,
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
        // SAFETY: 启用系统原生 DWM 四周柔和阴影（零进程内存增量）、初始化硬件优先 Direct2D 目标并同步半透明属性
        unsafe {
            enable_dwm_native_shadow(hwnd);
            if initial_opacity < 100 {
                let alpha = ((u32::from(initial_opacity) * 255 + 50) / 100).clamp(51, 255) as u8;
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            }
            let state = &mut *inner_ptr;
            state.init_render_resources(hwnd, sz.width, sz.height)?;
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
        // SAFETY: 停止动画定时器、解绑指针、彻底释放 Direct2D 渲染表面与位图、修剪冷工作集页再通知代理收尾
        unsafe {
            let _ = KillTimer(Some(hwnd), PIN_HUD_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            boxed.mosaic_bitmap = None;
            boxed.base_bitmap = None;
            boxed.brush = None;
            boxed.rt = None;
            boxed.dwrite = None;
            boxed.d2d_factory = None;
            crate::diagnostics::trim_process_working_set();
            boxed.delegate.on_destroyed();
        }
        return LRESULT(0);
    }

    // SAFETY: 单线程有效借用
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCCALCSIZE => LRESULT(0),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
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
            if state.rt_size != (w, h) {
                if let Some(rt) = state.rt.as_ref() {
                    // SAFETY: 仅在视口像素尺寸真实变化时调整 Direct2D 表面（视口严格封顶屏幕尺寸，零巨型表面分配）
                    unsafe {
                        if rt
                            .Resize(&D2D_SIZE_U {
                                width: w,
                                height: h,
                            })
                            .is_ok()
                        {
                            state.rt_size = (w, h);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PIN_HUD_TIMER_ID => {
            let resp = state.delegate.on_timer();
            apply_pin_response(hwnd, resp);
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
        WM_MBUTTONDOWN => {
            let resp = state.delegate.on_middle_down();
            apply_pin_response(hwnd, resp);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (resp, menu_opt) = state.delegate.on_right_up();
            apply_pin_response(hwnd, resp);
            if let Some(menu_state) = menu_opt {
                let loc = state.locale.borrow();
                show_pin_context_menu(hwnd, menu_state, &loc);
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
            // SAFETY: 检测 Ctrl 状态（Ctrl+滚轮调透明度，普通滚轮左上角锚点丝滑缩放）
            let ctrl_down = unsafe { (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0 };
            let resp = state.delegate.on_mouse_wheel(step_val, ctrl_down);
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
            // SAFETY: BeginPaint / EndPaint 配对渲染底图、标注、可选轮廓与左上角缩放比例 HUD
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let w_u32 = (rc.right - rc.left).max(1) as u32;
                let h_u32 = (rc.bottom - rc.top).max(1) as u32;
                let w = w_u32 as f32;
                let h = h_u32 as f32;

                let mut need_recreate = false;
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
                            text_formats: &mut state.text_formats,
                        };
                        state.delegate.on_paint(&mut ctx);
                    }
                    if rt.EndDraw(None, None).is_err() {
                        need_recreate = true;
                    }
                }
                let _ = EndPaint(hwnd, &ps);

                if need_recreate {
                    // 显卡驱动重置或 RDP 切换导致 D2DERR_RECREATE_TARGET 时自动无感重建渲染目标
                    state.mosaic_bitmap = None;
                    state.base_bitmap = None;
                    state.brush = None;
                    state.rt = None;
                    if state.init_render_resources(hwnd, w_u32, h_u32).is_ok() {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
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

/// 为无边框贴图启用 Win10/Win11 原生 DWM 四周柔和阴影（由 dwm.exe GPU 合成，进程工作集增量 ≈ 0 KB）
unsafe fn enable_dwm_native_shadow(hwnd: HWND) {
    let policy = DWMNCRP_ENABLED;
    // SAFETY: 声明由系统 DWM 渲染非客户区柔和阴影；调用失败在旧环境安全忽略
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&raw const policy).cast::<c_void>(),
            size_of::<windows::Win32::Graphics::Dwm::DWMNCRENDERINGPOLICY>() as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: 1,
            cxRightWidth: 1,
            cyTopHeight: 1,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        // Win11 专属：保持直角不裁切贴图像素，并屏蔽系统默认 1px 彩边让 D2D 逆光边缘独立呈现（Win10 自动忽略）
        let corner = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast::<c_void>(),
            size_of::<windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let border_none: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_none).cast::<c_void>(),
            size_of::<u32>() as u32,
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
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
        PinResponse::CloseWindow => {
            // SAFETY: 销毁当前贴图窗口
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn decode_pin_menu_command(raw: usize) -> Option<PinMenuCommand> {
    match raw {
        CMD_PIN_COPY => Some(PinMenuCommand::CopyImage),
        CMD_PIN_SAVE => Some(PinMenuCommand::SavePng),
        CMD_PIN_TOGGLE_TOOLBAR => Some(PinMenuCommand::ToggleToolbar),
        CMD_PIN_TOGGLE_BORDER => Some(PinMenuCommand::ToggleBorder),
        CMD_PIN_SCALE_33 => Some(PinMenuCommand::SetScalePercent(33)),
        CMD_PIN_SCALE_50 => Some(PinMenuCommand::SetScalePercent(50)),
        CMD_PIN_SCALE_100 => Some(PinMenuCommand::SetScalePercent(100)),
        CMD_PIN_SCALE_200 => Some(PinMenuCommand::SetScalePercent(200)),
        CMD_PIN_SCALE_RESET => Some(PinMenuCommand::ResetScale),
        CMD_PIN_OPACITY_33 => Some(PinMenuCommand::SetOpacityPercent(33)),
        CMD_PIN_OPACITY_66 => Some(PinMenuCommand::SetOpacityPercent(66)),
        CMD_PIN_OPACITY_100 => Some(PinMenuCommand::SetOpacityPercent(100)),
        CMD_PIN_OPACITY_RESET => Some(PinMenuCommand::ResetOpacity),
        CMD_PIN_CLOSE => Some(PinMenuCommand::ClosePin),
        CMD_PIN_DESTROY => Some(PinMenuCommand::DestroyPin),
        _ => None,
    }
}

/// 弹出四分区 + 二级子菜单结构的贴图右键菜单（严格遵守 Win32 子菜单所有权移交规范，零句柄泄露）
fn show_pin_context_menu(hwnd: HWND, state: PinMenuState, loc: &LocaleCatalog) {
    // SAFETY: 创建根弹出菜单，由 OwnedMenu 在函数返回时自动递归销毁全部已挂载子菜单
    let Ok(raw_menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let Some(menu) = OwnedMenu::new(raw_menu) else {
        return;
    };

    // === 区域 1：复制 / 另存为 ===
    append_item(&menu, MF_STRING, CMD_PIN_COPY, loc.get(TextKey::PinCopy));
    append_item(&menu, MF_STRING, CMD_PIN_SAVE, loc.get(TextKey::PinSaveAs));
    append_sep(&menu);

    // === 区域 2：工具栏 / 轮廓 / 缩放(二级) / 透明度(二级) ===
    let tb_flag = MF_STRING
        | if state.toolbar_visible {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
    append_item(
        &menu,
        tb_flag,
        CMD_PIN_TOGGLE_TOOLBAR,
        loc.get(TextKey::PinToolbar),
    );

    let border_flag = MF_STRING
        | if state.show_border {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
    append_item(
        &menu,
        border_flag,
        CMD_PIN_TOGGLE_BORDER,
        loc.get(TextKey::PinBorder),
    );

    if let Some(zoom_sub) = create_popup_owned() {
        for (pct, cmd) in [
            (33u32, CMD_PIN_SCALE_33),
            (50, CMD_PIN_SCALE_50),
            (100, CMD_PIN_SCALE_100),
            (200, CMD_PIN_SCALE_200),
        ] {
            let flag = MF_STRING
                | if state.scale_percent == pct {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            append_item(&zoom_sub, flag, cmd, &format!("{pct}%"));
        }
        append_sep(&zoom_sub);
        append_item(
            &zoom_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt1(TextKey::PinCurrentZoom, &state.scale_percent.to_string()),
        );
        append_item(
            &zoom_sub,
            MF_STRING,
            CMD_PIN_SCALE_RESET,
            loc.get(TextKey::PinReset),
        );
        append_submenu(&menu, zoom_sub, loc.get(TextKey::PinZoom));
    }

    if let Some(opacity_sub) = create_popup_owned() {
        for (pct, cmd) in [
            (33u8, CMD_PIN_OPACITY_33),
            (66, CMD_PIN_OPACITY_66),
            (100, CMD_PIN_OPACITY_100),
        ] {
            let flag = MF_STRING
                | if state.opacity_percent == pct {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            append_item(&opacity_sub, flag, cmd, &format!("{pct}%"));
        }
        append_sep(&opacity_sub);
        append_item(
            &opacity_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt1(
                TextKey::PinCurrentOpacity,
                &state.opacity_percent.to_string(),
            ),
        );
        append_item(
            &opacity_sub,
            MF_STRING,
            CMD_PIN_OPACITY_RESET,
            loc.get(TextKey::PinReset),
        );
        append_submenu(&menu, opacity_sub, loc.get(TextKey::PinOpacity));
    }

    append_sep(&menu);

    // === 区域 3：关闭 / 销毁 ===
    append_item(&menu, MF_STRING, CMD_PIN_CLOSE, loc.get(TextKey::PinClose));
    append_item(
        &menu,
        MF_STRING,
        CMD_PIN_DESTROY,
        loc.get(TextKey::PinDestroy),
    );

    append_sep(&menu);

    // === 区域 4：当前原图像素（333x111）▶ 二级菜单显示图片基本信息 ===
    let pixel_title = format!("{}×{}", state.base_width, state.base_height);
    if let Some(info_sub) = create_popup_owned() {
        let mem_mb = format!("{:.2}", (state.base_memory_bytes as f64) / (1024.0 * 1024.0));
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt2(
                TextKey::PinInfoOrig,
                &state.base_width.to_string(),
                &state.base_height.to_string(),
            ),
        );
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt3(
                TextKey::PinInfoDisplay,
                &state.current_width.to_string(),
                &state.current_height.to_string(),
                &state.scale_percent.to_string(),
            ),
        );
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt2(
                TextKey::PinInfoPos,
                &state.origin.x.to_string(),
                &state.origin.y.to_string(),
            ),
        );
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt1(TextKey::PinInfoOpacity, &state.opacity_percent.to_string()),
        );
        let border_state = if state.show_border {
            loc.get(TextKey::PinInfoOn)
        } else {
            loc.get(TextKey::PinInfoOff)
        };
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt1(TextKey::PinInfoBorder, border_state),
        );
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt1(
                TextKey::PinInfoAnnotations,
                &state.annotation_count.to_string(),
            ),
        );
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            loc.get(TextKey::PinInfoFormat),
        );
        append_item(
            &info_sub,
            MF_STRING | MF_GRAYED,
            0,
            &loc.fmt1(TextKey::PinInfoMem, &mem_mb),
        );
        append_submenu(&menu, info_sub, &pixel_title);
    }

    let mut pt = POINT::default();
    // SAFETY: 在光标处弹出贴图四分区右键菜单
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

fn create_popup_owned() -> Option<OwnedMenu> {
    // SAFETY: 创建临时二级子菜单并交由 OwnedMenu 守卫，挂载至父菜单成功后移交所有权
    let raw = unsafe { CreatePopupMenu() }.ok()?;
    OwnedMenu::new(raw)
}

fn append_submenu(parent: &OwnedMenu, sub: OwnedMenu, label: &str) {
    let w = to_wide_null(label);
    let sub_id = sub.raw().0 as usize;
    // SAFETY: parent 与 sub 均为有效 HMENU；挂载成功后 Win32 父菜单接管子菜单销毁责任，forget(sub) 避免双重释放
    let ok = unsafe { AppendMenuW(parent.raw(), MF_POPUP, sub_id, as_pcwstr(&w)) }.is_ok();
    if ok {
        forget(sub);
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
