//! 无边框置顶桌面贴图（Pin）DirectComposition 原生窗口宿主
//!
//! @description 采用纯净 `WS_POPUP | WS_EX_NOREDIRECTIONBITMAP` + 共享 D3D11/Direct2D 1.1/DirectComposition 预乘 Alpha 单窗管线，
//!              彻底消除 `WS_THICKFRAME` / `DwmExtendFrameIntoClientArea` 带来的毛玻璃激活边与最小尺寸拉伸畸变；
//!              在图片像素严格外围渲染基于人眼视觉敏感度设计的双层接触+扩散柔光阴影（零内边框、离屏边自动收零、
//!              O(screen) 视口裁剪恒定内存、GPU 无闪烁透明度、标准箭头指针与防误触中键 100% 缩放重置）
//! @author Ahxin
//! @date 2026-12-30

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{forget, size_of};
use std::path::PathBuf;
use std::rc::Rc;

use ergonkit_core::common::{
    ErgonError, ErgonResult, LocaleCatalog, PhysicalPoint, PhysicalRect, TextKey,
};
use ergonkit_core::screenshot::{AnnotationItem, BgraImage, PinShadowInsets};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory,
    ID2D1Factory1, ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionEffectGroup, IDCompositionTarget,
    IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu,
    CS_DBLCLKS, GWLP_USERDATA, IDC_ARROW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WHEEL_DELTA, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NULL, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::Matrix3x2;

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

/// UI 线程按需懒加载共享的 Direct3D 11 / Direct2D 1.1 / DirectComposition 后端
///
/// 多张贴图同时存活时复用同一套 GPU 设备零重复开销；最后一张贴图销毁时立刻 Trim 并彻底释放，确保托盘静默态 < 10 MB。
struct SharedDCompBackend {
    _d3d_device: ID3D11Device,
    dxgi_device: IDXGIDevice,
    dxgi_factory: IDXGIFactory2,
    d2d_factory: ID2D1Factory1,
    d2d_device: ID2D1Device,
    dwrite: IDWriteFactory,
    dcomp_device: IDCompositionDevice,
    active_pins: usize,
}

impl SharedDCompBackend {
    fn create() -> ErgonResult<Self> {
        // SAFETY: 优先创建硬件 D3D11 设备（BGRA 支持），无 GPU/RDP 环境自动无缝回退 WARP
        unsafe {
            let create_d3d = |driver: D3D_DRIVER_TYPE| -> windows::core::Result<ID3D11Device> {
                let mut dev = None;
                D3D11CreateDevice(
                    None,
                    driver,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    None,
                )?;
                dev.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))
            };

            let d3d_device = create_d3d(D3D_DRIVER_TYPE_HARDWARE)
                .or_else(|_| create_d3d(D3D_DRIVER_TYPE_WARP))
                .map_err(|e| ErgonError::Graphics(format!("Pin D3D11 设备初始化失败: {e}")))?;

            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| ErgonError::Graphics(format!("Pin IDXGIDevice 转换失败: {e}")))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| ErgonError::Graphics(format!("Pin GetAdapter 失败: {e}")))?;
            let dxgi_factory: IDXGIFactory2 = adapter
                .GetParent()
                .map_err(|e| ErgonError::Graphics(format!("Pin IDXGIFactory2 获取失败: {e}")))?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| ErgonError::Graphics(format!("Pin D2D1Factory1 失败: {e}")))?;
            let d2d_device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| ErgonError::Graphics(format!("Pin ID2D1Device 失败: {e}")))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| ErgonError::Graphics(format!("Pin DirectWrite 失败: {e}")))?;
            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| ErgonError::Graphics(format!("Pin DirectComposition 失败: {e}")))?;

            Ok(Self {
                _d3d_device: d3d_device,
                dxgi_device,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dwrite,
                dcomp_device,
                active_pins: 0,
            })
        }
    }

    fn trim_gpu(&self) {
        // SAFETY: 通知 DXGI 驱动立即释放闲置临时显存表面
        unsafe {
            if let Ok(dev3) = self.dxgi_device.cast::<IDXGIDevice3>() {
                dev3.Trim();
            }
        }
    }
}

thread_local! {
    static SHARED_DCOMP: RefCell<Option<SharedDCompBackend>> = const { RefCell::new(None) };
}

fn acquire_shared_backend() -> ErgonResult<(
    IDXGIDevice,
    IDXGIFactory2,
    ID2D1Factory1,
    ID2D1Device,
    IDWriteFactory,
    IDCompositionDevice,
)> {
    SHARED_DCOMP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(SharedDCompBackend::create()?);
        }
        let Some(b) = slot.as_mut() else {
            return Err(ErgonError::Graphics(String::from("Pin 共享 GPU 后端未就绪")));
        };
        b.active_pins = b.active_pins.saturating_add(1);
        Ok((
            b.dxgi_device.clone(),
            b.dxgi_factory.clone(),
            b.d2d_factory.clone(),
            b.d2d_device.clone(),
            b.dwrite.clone(),
            b.dcomp_device.clone(),
        ))
    })
}

fn release_shared_backend() {
    SHARED_DCOMP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(b) = slot.as_mut() {
            b.active_pins = b.active_pins.saturating_sub(1);
            b.trim_gpu();
            if b.active_pins == 0 {
                *slot = None;
            }
        }
    });
}

fn invalidate_shared_backend() {
    SHARED_DCOMP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(b) = slot.as_ref() {
            b.trim_gpu();
        }
        *slot = None;
    });
}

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

/// 贴图窗口 DirectComposition 渲染上下文（全程 LINEAR 平滑采样 + 零内边框纯外围柔和阴影 + 左上角纯百分比 HUD）
pub struct PinRenderContext<'a> {
    viewport_w: f32,
    viewport_h: f32,
    shadow_insets: PinShadowInsets,
    base_w: u32,
    base_h: u32,
    factory: &'a ID2D1Factory,
    dwrite: &'a IDWriteFactory,
    rt: &'a ID2D1RenderTarget,
    brush: &'a ID2D1SolidColorBrush,
    base_bitmap: &'a ID2D1Bitmap,
    mosaic_bitmap: &'a mut Option<(u64, ID2D1Bitmap)>,
    text_formats: &'a mut TextFormatCache,
}

impl PinRenderContext<'_> {
    /// 绘制视口裁剪后的纯外围柔和阴影轮廓（零内边框、零毛玻璃）、1:1 平滑采样底图、无损矢量标注及可视区左上角缩放 HUD
    #[allow(clippy::too_many_arguments)]
    pub fn draw_frame(
        &mut self,
        logical_rect: PhysicalRect,
        viewport_rect: PhysicalRect,
        show_border: bool,
        _toolbar_visible: bool,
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

        let img_l = self.shadow_insets.left as f32;
        let img_t = self.shadow_insets.top as f32;
        let img_r = img_l + self.viewport_w;
        let img_b = img_t + self.viewport_h;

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
            right: ((off_x + self.viewport_w) * base_w / logical_w).clamp(0.0, base_w),
            bottom: ((off_y + self.viewport_h) * base_h / logical_h).clamp(0.0, base_h),
        };
        let img_dst = D2D_RECT_F {
            left: img_l,
            top: img_t,
            right: img_r,
            bottom: img_b,
        };

        // SAFETY: 处于 BeginDraw / EndDraw 之间，清空透明背景 → 绘制纯外围人因柔光阴影 → 覆绘不透明底图与裁剪标注 → HUD
        unsafe {
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            // 2. 人因视觉科学双层外围阴影轮廓（接触影抓取瞬时图底分离注意力 + 环境柔光影建立克制悬浮层深，0px 侵占图片内部）
            if show_border && !self.shadow_insets.is_zero() {
                draw_perceptual_outer_shadow(self.rt, self.brush, img_dst, self.shadow_insets);
            }

            // 3. 在图片真实像素矩形上不透明 1:1 覆绘底图（彻底遮蔽内部阴影，不绘任何内边框，保持画面 100% 原始纯净）
            self.rt.DrawBitmap(
                active_bmp,
                Some(&img_dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                Some(&src),
            );

            // 4. 在图片可视矩形裁剪域内通过 2D 缩放 + 视口平移矩阵精确叠加无损矢量标注
            if !items.is_empty() || draft.is_some() {
                self.rt
                    .PushAxisAlignedClip(&img_dst, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let sx = logical_w / base_w;
                let sy = logical_h / base_h;
                let scale_mat = Matrix3x2 {
                    m11: sx,
                    m12: 0.0,
                    m21: 0.0,
                    m22: sy,
                    m31: img_l - off_x,
                    m32: img_t - off_y,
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
                self.rt.PopAxisAlignedClip();
            }

            // 5. 图片可视区左上角缩放比例纯百分比 HUD（放大超屏时亦始终清晰可见，不写入复制/保存导出图）
            if let Some((pct, alpha)) = zoom_hud {
                if alpha > 0.01 && self.viewport_w >= 36.0 && self.viewport_h >= 22.0 {
                    let compact = self.viewport_w < 78.0 || self.viewport_h < 40.0;
                    let margin = if compact { 4.0 } else { 8.0 };
                    let pill_w = if compact {
                        (self.viewport_w - margin * 2.0).clamp(32.0, 48.0)
                    } else if pct >= 100 {
                        54.0
                    } else {
                        48.0
                    };
                    let pill_h = if compact {
                        (self.viewport_h - margin * 2.0).clamp(16.0, 20.0)
                    } else {
                        24.0
                    };
                    let pill_rect = D2D_RECT_F {
                        left: img_l + margin,
                        top: img_t + margin,
                        right: (img_l + margin + pill_w).min(img_r - 2.0),
                        bottom: (img_t + margin + pill_h).min(img_b - 2.0),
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

/// 基于人眼视觉科学（视网膜中心-周边对比敏感度 + 韦伯-费希纳平滑衰减 + 顶光微下偏物理悬浮层深）绘制纯外围柔光阴影
///
/// - **环境柔光扩散影（9 层平滑衰减，`3.2..13.8px`、`dy = +1.8px`）**：建立克制优雅的浮层高度感，零色阶马赫带，无夸张黑圈；
/// - **紧贴边缘接触影（3 层锐利微扩散，`0.85..2.4px`、`dy = +0.5px`）**：在白底文档与深色 IDE 上都能一眼完成图底分离（总峰值 α ≈ 0.31）；
/// - 仅在 `insets > 0` 的未裁切外露边外扩，被屏幕裁切的一侧自动贴边收零，且紧随其后的不透明底图绘制保证 0px 侵入图片内部。
unsafe fn draw_perceptual_outer_shadow(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    img: D2D_RECT_F,
    insets: PinShadowInsets,
) {
    // 冷墨色基底（rgb(8, 12, 20)），在浅色背景上比纯黑更通透干净
    const R: f32 = 8.0 / 255.0;
    const G: f32 = 12.0 / 255.0;
    const B: f32 = 20.0 / 255.0;

    let l_scale = if insets.left > 0 { 1.0 } else { 0.0 };
    let t_scale = if insets.top > 0 { 1.0 } else { 0.0 };
    let r_scale = if insets.right > 0 { 1.0 } else { 0.0 };
    let b_scale = if insets.bottom > 0 { 1.0 } else { 0.0 };

    // 1. 环境柔光扩散层（从最外圈由浅入深叠加，平滑收敛至 0 杜绝硬切边与马赫带）
    const AMBIENT_SHELLS: [(f32, f32); 9] = [
        (13.8, 0.004),
        (12.4, 0.006),
        (11.0, 0.009),
        (9.6, 0.013),
        (8.2, 0.018),
        (6.8, 0.024),
        (5.5, 0.030),
        (4.3, 0.036),
        (3.2, 0.042),
    ];
    for (spread, alpha) in AMBIENT_SHELLS {
        let dy = 1.8 * b_scale;
        let top_exp = (spread - 1.8).max(0.5) * t_scale;
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: img.left - spread * l_scale,
                top: img.top - top_exp,
                right: img.right + spread * r_scale,
                bottom: img.bottom + (spread + dy) * b_scale,
            },
            radiusX: spread * 0.78,
            radiusY: spread * 0.78,
        };
        // SAFETY: 处于 BeginDraw / EndDraw 之间，复用单画刷设置颜色并填充柔光阴影壳
        unsafe {
            brush.SetColor(&D2D1_COLOR_F {
                r: R,
                g: G,
                b: B,
                a: alpha,
            });
            rt.FillRoundedRectangle(&rr, brush);
        }
    }

    // 2. 近距接触影（0..3px 紧贴图片外缘，提供预注意级别的清晰图底边界而不形成生硬边框）
    const CONTACT_SHELLS: [(f32, f32, f32); 3] = [
        (2.4, 0.5, 0.052),
        (1.5, 0.35, 0.075),
        (0.85, 0.2, 0.115),
    ];
    for (spread, dy, alpha) in CONTACT_SHELLS {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: img.left - spread * l_scale,
                top: img.top - (spread - dy * 0.5).max(0.4) * t_scale,
                right: img.right + spread * r_scale,
                bottom: img.bottom + (spread + dy) * b_scale,
            },
            radiusX: spread + 0.5,
            radiusY: spread + 0.5,
        };
        // SAFETY: 绘制紧贴图片外围的细腻接触影
        unsafe {
            brush.SetColor(&D2D1_COLOR_F {
                r: R,
                g: G,
                b: B,
                a: alpha,
            });
            rt.FillRoundedRectangle(&rr, brush);
        }
    }
}

/// 贴图窗口业务代理接口（完全 Safe，由 `ergonkit-features::screenshot::pin_session` 实现）
pub trait PinWindowDelegate {
    /// 只读访问原始底图供宿主创建初始/设备重建后的 Direct2D 位图（零克隆）
    fn with_base_image(&self, f: &mut dyn FnMut(&BgraImage));
    /// 返回 `(图片可视视口矩形, 外围阴影扩展边距, 初始不透明度 20..=100)`
    fn initial_geometry(&self) -> (PhysicalRect, PinShadowInsets, u8);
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
    /// 鼠标中键抬起（用于防误触一键重置缩放率至 100%）
    fn on_middle_up(&mut self) -> PinResponse;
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

    /// 同步更新图片视口几何与外围阴影扩展边距（调整 SwapChain + SetWindowPos 并安排同消息回合零延迟 GPU 提交）
    pub fn set_viewport_and_shadow_atomic(
        self,
        viewport: PhysicalRect,
        shadow_insets: PinShadowInsets,
    ) {
        let vp_w = viewport.width().max(1) as u32;
        let vp_h = viewport.height().max(1) as u32;
        let hwnd_rect = shadow_insets.expand_rect(viewport);
        let sw_w = hwnd_rect.width().max(1) as u32;
        let sw_h = hwnd_rect.height().max(1) as u32;

        // SAFETY: 在主 UI 线程借用只读 PinWindowInner，通过独立 RefCell<PinRenderState> 无别名冲突更新几何与 SwapChain
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PinWindowInner;
            if ptr.is_null() {
                return;
            }
            let inner = &*ptr;
            {
                let mut r = inner.render.borrow_mut();
                r.viewport_size = (vp_w, vp_h);
                r.shadow_insets = shadow_insets;
                if r.swap_size != (sw_w, sw_h) {
                    let _ = r.resize_swap_chain(sw_w, sw_h);
                }
                r.needs_present = true;
            }
            let _ = SetWindowPos(
                self.hwnd,
                None,
                hwnd_rect.left,
                hwnd_rect.top,
                sw_w as i32,
                sw_h as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            // 若当前不在 delegate 回调栈内（如外部调用），立即同步渲染；否则由回调返回处立即同帧提交
            if inner.delegate.try_borrow_mut().is_ok() {
                render_and_present(self.hwnd, inner);
            }
        }
    }

    /// 仅移动贴图窗口位置（屏内高频拖拽零尺寸/阴影变更路径，零 GPU 重绘）
    pub fn set_position(self, viewport_origin: PhysicalPoint, shadow_insets: PinShadowInsets) {
        // SAFETY: 按屏幕绝对位移丝滑移动无边框贴图窗（扣除左/上外围阴影偏移使图片精准跟随鼠标）
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                viewport_origin.x - shadow_insets.left,
                viewport_origin.y - shadow_insets.top,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 通过 DirectComposition EffectGroup 零闪烁 GPU 实时更新整窗不透明度（图片与外围阴影同步淡化，无需 WS_EX_LAYERED）
    pub fn set_opacity(self, opacity_percent: u8, _alpha: u8) {
        let opacity = (f32::from(opacity_percent.clamp(20, 100))) / 100.0;
        // SAFETY: 在主 UI 线程借用独立 RefCell<PinRenderState> 更新 DirectComposition Visual 透明度并立即 Commit
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PinWindowInner;
            if ptr.is_null() {
                return;
            }
            let inner = &*ptr;
            let mut r = inner.render.borrow_mut();
            r.opacity_f32 = opacity;
            if let (Some(effect), Some(dcomp)) = (r.dcomp_effect.as_ref(), r.dcomp_device.as_ref()) {
                let _ = effect.SetOpacity2(opacity);
                let _ = dcomp.Commit();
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
        // SAFETY: 前置并授予键盘焦点（纯净 WS_POPUP 无非客户区框架，获焦零毛玻璃变化）
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// 请求重绘贴图窗口（安全支持跨窗口如浮动工具栏触发）
    pub fn repaint(self) {
        // SAFETY: 标记窗口客户区失效触发 WM_PAINT
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 同步零延迟立刻 GPU 重绘贴图视口（用于视口与阴影尺寸未变时的 500% 缩放/丝滑平移，零 SetWindowPos 与零表面重分配）
    pub fn repaint_now(self) {
        // SAFETY: 在主 UI 线程借用独立 RefCell 标记并按需同步提交 DirectComposition 帧（< 0.5ms）
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PinWindowInner;
            if ptr.is_null() {
                return;
            }
            let inner = &*ptr;
            inner.render.borrow_mut().needs_present = true;
            if inner.delegate.try_borrow_mut().is_ok() {
                render_and_present(self.hwnd, inner);
            }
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

struct PinRenderState {
    base_size: (u32, u32),
    viewport_size: (u32, u32),
    shadow_insets: PinShadowInsets,
    swap_size: (u32, u32),
    opacity_f32: f32,
    needs_present: bool,
    backend_acquired: bool,
    dxgi_device: Option<IDXGIDevice>,
    dxgi_factory: Option<IDXGIFactory2>,
    d2d_factory: Option<ID2D1Factory1>,
    d2d_device: Option<ID2D1Device>,
    dwrite: Option<IDWriteFactory>,
    dcomp_device: Option<IDCompositionDevice>,
    swap_chain: Option<IDXGISwapChain1>,
    d2d_ctx: Option<ID2D1DeviceContext>,
    target_bmp: Option<ID2D1Bitmap1>,
    brush: Option<ID2D1SolidColorBrush>,
    base_bitmap: Option<ID2D1Bitmap>,
    mosaic_bitmap: Option<(u64, ID2D1Bitmap)>,
    dcomp_target: Option<IDCompositionTarget>,
    dcomp_visual: Option<IDCompositionVisual>,
    dcomp_effect: Option<IDCompositionEffectGroup>,
    text_formats: TextFormatCache,
    current_cursor: OverlayCursor,
    middle_down_inside: bool,
}

impl PinRenderState {
    fn init_render_resources(
        &mut self,
        hwnd: HWND,
        swap_w: u32,
        swap_h: u32,
        delegate: &dyn PinWindowDelegate,
    ) -> ErgonResult<()> {
        let w = swap_w.max(1);
        let h = swap_h.max(1);

        if !self.backend_acquired {
            let (dxgi_device, dxgi_factory, d2d_factory, d2d_device, dwrite, dcomp_device) =
                acquire_shared_backend()?;
            self.dxgi_device = Some(dxgi_device);
            self.dxgi_factory = Some(dxgi_factory);
            self.d2d_factory = Some(d2d_factory);
            self.d2d_device = Some(d2d_device);
            self.dwrite = Some(dwrite);
            self.dcomp_device = Some(dcomp_device);
            self.backend_acquired = true;
        }

        let (Some(dxgi_device), Some(dxgi_factory), Some(d2d_device), Some(dcomp_device)) = (
            self.dxgi_device.as_ref(),
            self.dxgi_factory.as_ref(),
            self.d2d_device.as_ref(),
            self.dcomp_device.as_ref(),
        ) else {
            return Err(ErgonError::Graphics(String::from("Pin GPU 后端缺失")));
        };

        // SAFETY: 创建预乘 Alpha DirectComposition SwapChain、Direct2D DeviceContext、底图与 Visual 树
        unsafe {
            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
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
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = dxgi_factory
                .CreateSwapChainForComposition(dxgi_device, &sc_desc, None)
                .map_err(|e| {
                    ErgonError::Graphics(format!("Pin CreateSwapChainForComposition 失败: {e}"))
                })?;

            let d2d_ctx = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| ErgonError::Graphics(format!("Pin CreateDeviceContext 失败: {e}")))?;
            d2d_ctx.SetDpi(96.0, 96.0);

            let target_bmp = bind_swap_chain_target(&swap_chain, &d2d_ctx)?;

            let brush = d2d_ctx
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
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
            let rt_ref: &ID2D1RenderTarget = &d2d_ctx;
            delegate.with_base_image(&mut |img| {
                bmp_res = Some(
                    rt_ref
                        .CreateBitmap(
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
            let base_bitmap =
                bmp_res.ok_or_else(|| ErgonError::Graphics(String::from("Pin 底图未提供")))??;

            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| ErgonError::Graphics(format!("Pin CreateTargetForHwnd 失败: {e}")))?;
            let dcomp_visual = dcomp_device
                .CreateVisual()
                .map_err(|e| ErgonError::Graphics(format!("Pin CreateVisual 失败: {e}")))?;
            let dcomp_effect = dcomp_device
                .CreateEffectGroup()
                .map_err(|e| ErgonError::Graphics(format!("Pin CreateEffectGroup 失败: {e}")))?;
            dcomp_effect
                .SetOpacity2(self.opacity_f32)
                .map_err(|e| ErgonError::Graphics(format!("Pin SetOpacity 失败: {e}")))?;
            dcomp_visual
                .SetEffect(&dcomp_effect)
                .map_err(|e| ErgonError::Graphics(format!("Pin SetEffect 失败: {e}")))?;
            dcomp_visual
                .SetContent(&swap_chain)
                .map_err(|e| ErgonError::Graphics(format!("Pin SetContent 失败: {e}")))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| ErgonError::Graphics(format!("Pin SetRoot 失败: {e}")))?;
            let _ = dcomp_device.Commit();

            self.swap_size = (w, h);
            self.swap_chain = Some(swap_chain);
            self.d2d_ctx = Some(d2d_ctx);
            self.target_bmp = Some(target_bmp);
            self.brush = Some(brush);
            self.base_bitmap = Some(base_bitmap);
            self.mosaic_bitmap = None;
            self.dcomp_target = Some(dcomp_target);
            self.dcomp_visual = Some(dcomp_visual);
            self.dcomp_effect = Some(dcomp_effect);
        }
        Ok(())
    }

    fn resize_swap_chain(&mut self, new_w: u32, new_h: u32) -> ErgonResult<()> {
        let w = new_w.max(1);
        let h = new_h.max(1);
        let (Some(sc), Some(ctx)) = (self.swap_chain.as_ref(), self.d2d_ctx.as_ref()) else {
            return Ok(());
        };
        // SAFETY: 必须先解绑 D2D 目标并释放 target_bmp 引用，再执行 DXGI ResizeBuffers 并重绑表面
        unsafe {
            ctx.SetTarget(None);
            self.target_bmp = None;
            sc.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
                .map_err(|e| ErgonError::Graphics(format!("Pin ResizeBuffers 失败: {e}")))?;
            let next_target = bind_swap_chain_target(sc, ctx)?;
            self.target_bmp = Some(next_target);
            self.swap_size = (w, h);
        }
        Ok(())
    }

    fn release_gpu_resources(&mut self) {
        if let Some(ctx) = self.d2d_ctx.as_ref() {
            // SAFETY: 释放前解绑当前渲染目标避免 COM 引用残留
            unsafe {
                ctx.SetTarget(None);
            }
        }
        self.mosaic_bitmap = None;
        self.base_bitmap = None;
        self.brush = None;
        self.target_bmp = None;
        self.d2d_ctx = None;
        self.dcomp_effect = None;
        self.dcomp_visual = None;
        self.dcomp_target = None;
        self.swap_chain = None;
        self.dcomp_device = None;
        self.dwrite = None;
        self.d2d_device = None;
        self.d2d_factory = None;
        self.dxgi_factory = None;
        self.dxgi_device = None;
        if self.backend_acquired {
            self.backend_acquired = false;
            release_shared_backend();
        }
    }

    fn client_to_image_viewport(&self, raw_client: PhysicalPoint) -> (PhysicalPoint, bool) {
        let vx = raw_client.x - self.shadow_insets.left;
        let vy = raw_client.y - self.shadow_insets.top;
        let inside = vx >= 0
            && vy >= 0
            && vx < self.viewport_size.0 as i32
            && vy < self.viewport_size.1 as i32;
        (PhysicalPoint::new(vx, vy), inside)
    }
}

/// 将渲染状态与业务代理拆分为互不重叠的两个 RefCell，彻底消除 Win32 回调重入时的可变引用别名风险
struct PinWindowInner {
    render: RefCell<PinRenderState>,
    delegate: RefCell<Box<dyn PinWindowDelegate>>,
    locale: Rc<RefCell<LocaleCatalog>>,
}

fn render_and_present(hwnd: HWND, inner: &PinWindowInner) {
    let mut need_recreate = false;
    {
        let mut r = inner.render.borrow_mut();
        r.needs_present = false;
        let mut delegate = inner.delegate.borrow_mut();
        let PinRenderState {
            base_size,
            viewport_size,
            shadow_insets,
            d2d_factory,
            dwrite,
            d2d_ctx,
            brush,
            base_bitmap,
            mosaic_bitmap,
            text_formats,
            swap_chain,
            dcomp_device,
            ..
        } = &mut *r;

        if let (
            Some(factory),
            Some(dw),
            Some(ctx),
            Some(br),
            Some(base_bmp),
            Some(sc),
            Some(dcomp),
        ) = (
            d2d_factory.as_ref(),
            dwrite.as_ref(),
            d2d_ctx.as_ref(),
            brush.as_ref(),
            base_bitmap.as_ref(),
            swap_chain.as_ref(),
            dcomp_device.as_ref(),
        ) {
            let factory_base: &ID2D1Factory = factory;
            let rt_base: &ID2D1RenderTarget = ctx;
            // SAFETY: 在预乘 Alpha DirectComposition SwapChain 上绘制单帧并立即提交
            unsafe {
                ctx.BeginDraw();
                {
                    let mut rctx = PinRenderContext {
                        viewport_w: viewport_size.0.max(1) as f32,
                        viewport_h: viewport_size.1.max(1) as f32,
                        shadow_insets: *shadow_insets,
                        base_w: base_size.0,
                        base_h: base_size.1,
                        factory: factory_base,
                        dwrite: dw,
                        rt: rt_base,
                        brush: br,
                        base_bitmap: base_bmp,
                        mosaic_bitmap,
                        text_formats,
                    };
                    delegate.on_paint(&mut rctx);
                }
                if ctx.EndDraw(None, None).is_err()
                    || sc.Present(0, Default::default()).is_err()
                    || dcomp.Commit().is_err()
                {
                    need_recreate = true;
                }
            }
        }
    }

    if need_recreate {
        // 显卡驱动重置或 RDP 切换导致设备丢失时自动重建共享后端与当前贴图管线
        let mut r = inner.render.borrow_mut();
        let delegate = inner.delegate.borrow();
        let (sw_w, sw_h) = r.swap_size;
        r.release_gpu_resources();
        invalidate_shared_backend();
        if r.init_render_resources(hwnd, sw_w, sw_h, &**delegate).is_ok() {
            // SAFETY: 请求重新绘制恢复画面
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
}

unsafe fn bind_swap_chain_target(
    swap_chain: &IDXGISwapChain1,
    d2d_ctx: &ID2D1DeviceContext,
) -> ErgonResult<ID2D1Bitmap1> {
    // SAFETY: 从 SwapChain 0 号后备缓冲创建预乘 Alpha 目标位图并绑定至 DeviceContext
    unsafe {
        let surface: IDXGISurface = swap_chain
            .GetBuffer(0)
            .map_err(|e| ErgonError::Graphics(format!("Pin SwapChain GetBuffer 失败: {e}")))?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let target_bmp = d2d_ctx
            .CreateBitmapFromDxgiSurface(&surface, Some(&props))
            .map_err(|e| {
                ErgonError::Graphics(format!("Pin CreateBitmapFromDxgiSurface 失败: {e}"))
            })?;
        d2d_ctx.SetTarget(&target_bmp);
        Ok(target_bmp)
    }
}

/// 创建纯净无边框置顶桌面悬浮贴图窗口（DirectComposition 预乘 Alpha 外围柔和阴影，零毛玻璃零内边框）
pub fn create_pin_window(
    pin_id: u64,
    locale: Rc<RefCell<LocaleCatalog>>,
    delegate: Box<dyn PinWindowDelegate>,
) -> ErgonResult<PinWindowHandle> {
    let class_name = to_wide_null("Ergonkit.DesktopPinWindow");
    // SAFETY: 获取当前 EXE 模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    // SAFETY: 加载标准箭头指针，呈现轻盈自然的交互反馈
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

    let (viewport, shadow_insets, initial_opacity) = delegate.initial_geometry();
    let vp_w = viewport.width().max(1) as u32;
    let vp_h = viewport.height().max(1) as u32;
    let hwnd_rect = shadow_insets.expand_rect(viewport);
    let sw_w = hwnd_rect.width().max(1) as u32;
    let sw_h = hwnd_rect.height().max(1) as u32;

    let mut base_size = (1u32, 1u32);
    delegate.with_base_image(&mut |img| {
        base_size = (img.width, img.height);
    });

    let inner = Box::new(PinWindowInner {
        render: RefCell::new(PinRenderState {
            base_size,
            viewport_size: (vp_w, vp_h),
            shadow_insets,
            swap_size: (sw_w, sw_h),
            opacity_f32: (f32::from(initial_opacity.clamp(20, 100))) / 100.0,
            needs_present: false,
            backend_acquired: false,
            dxgi_device: None,
            dxgi_factory: None,
            d2d_factory: None,
            d2d_device: None,
            dwrite: None,
            dcomp_device: None,
            swap_chain: None,
            d2d_ctx: None,
            target_bmp: None,
            brush: None,
            base_bitmap: None,
            mosaic_bitmap: None,
            dcomp_target: None,
            dcomp_visual: None,
            dcomp_effect: None,
            text_formats: TextFormatCache::new(),
            current_cursor: OverlayCursor::Arrow,
            middle_down_inside: false,
        }),
        delegate: RefCell::new(delegate),
        locale,
    });
    let inner_ptr = Box::into_raw(inner);

    let wtitle = to_wide_null("ErgonkitPin");
    // SAFETY: 创建纯净 WS_POPUP + WS_EX_NOREDIRECTIONBITMAP 置顶工具窗（零非客户区框架、零毛玻璃、零冗余重定向位图）
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            WS_POPUP | WS_VISIBLE,
            hwnd_rect.left,
            hwnd_rect.top,
            sw_w as i32,
            sw_h as i32,
            None,
            None,
            Some(hinstance.into()),
            Some(inner_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: 创建失败立即回收 Box 防泄露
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
        // SAFETY: inner_ptr 在窗口销毁前始终有效，通过独立 RefCell 初始化 GPU 管线并提交首帧
        let inner_ref = unsafe { &*inner_ptr };
        {
            let mut r = inner_ref.render.borrow_mut();
            let d = inner_ref.delegate.borrow();
            r.init_render_resources(hwnd, sw_w, sw_h, &**d)?;
        }
        inner_ref.delegate.borrow_mut().on_attached(handle);
        render_and_present(hwnd, inner_ref);
        // SAFETY: 无激活显示置顶贴图窗
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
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
        // SAFETY: 停止定时器、解绑指针、彻底释放 DirectComposition/D2D/SwapChain 并修剪冷工作集页再通知代理收尾
        unsafe {
            let _ = KillTimer(Some(hwnd), PIN_HUD_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr);
            boxed.render.borrow_mut().release_gpu_resources();
            crate::diagnostics::trim_process_working_set();
            boxed.delegate.borrow_mut().on_destroyed();
        }
        return LRESULT(0);
    }

    // SAFETY: 以只读共享引用访问 PinWindowInner，内部由两个互不重叠的 RefCell 严格保证无可变别名
    let inner = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            let cur_id = inner.render.borrow().current_cursor.resource_id();
            // SAFETY: 按当前交互态切换系统标准指针
            unsafe {
                if let Ok(cur) = LoadCursorW(None, cur_id) {
                    let _ = SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_TIMER if wparam.0 == PIN_HUD_TIMER_ID => {
            let resp = inner.delegate.borrow_mut().on_timer();
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let raw_client = lparam_to_client(lparam);
            let (vp_pt, inside) = inner.render.borrow().client_to_image_viewport(raw_client);
            if !inside {
                return LRESULT(0);
            }
            let mut screen = POINT::default();
            // SAFETY: 前置获焦并捕获鼠标确保拖拽移出窗口边界仍可收到抬起消息
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = SetFocus(Some(hwnd));
                let _ = SetCapture(hwnd);
                let _ = GetCursorPos(&mut screen);
            }
            let resp = inner
                .delegate
                .borrow_mut()
                .on_left_down(vp_pt, PhysicalPoint::new(screen.x, screen.y));
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut screen = POINT::default();
            // SAFETY: 读取屏幕物理坐标供窗口无漂移拖拽
            unsafe {
                let _ = GetCursorPos(&mut screen);
            }
            let raw_client = lparam_to_client(lparam);
            let (vp_pt, _) = inner.render.borrow().client_to_image_viewport(raw_client);
            let (resp, cursor) = inner
                .delegate
                .borrow_mut()
                .on_mouse_move(vp_pt, PhysicalPoint::new(screen.x, screen.y));
            let cursor_changed = {
                let mut r = inner.render.borrow_mut();
                if cursor != r.current_cursor {
                    r.current_cursor = cursor;
                    true
                } else {
                    false
                }
            };
            if cursor_changed {
                // SAFETY: 立即切换鼠标光标形态
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, cursor.resource_id()) {
                        let _ = SetCursor(Some(cur));
                    }
                }
            }
            apply_pin_response(hwnd, inner, resp);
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
            let raw_client = lparam_to_client(lparam);
            let (vp_pt, _) = inner.render.borrow().client_to_image_viewport(raw_client);
            let resp = inner
                .delegate
                .borrow_mut()
                .on_left_up(vp_pt, PhysicalPoint::new(screen.x, screen.y));
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let raw_client = lparam_to_client(lparam);
            let (vp_pt, inside) = inner.render.borrow().client_to_image_viewport(raw_client);
            if !inside {
                return LRESULT(0);
            }
            let resp = inner.delegate.borrow_mut().on_left_double_click(vp_pt);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            let raw_client = lparam_to_client(lparam);
            let mut r = inner.render.borrow_mut();
            let (_, inside) = r.client_to_image_viewport(raw_client);
            r.middle_down_inside = inside;
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            let raw_client = lparam_to_client(lparam);
            let should_trigger = {
                let mut r = inner.render.borrow_mut();
                let (_, inside) = r.client_to_image_viewport(raw_client);
                let ok = r.middle_down_inside && inside;
                r.middle_down_inside = false;
                ok
            };
            if should_trigger {
                let resp = inner.delegate.borrow_mut().on_middle_up();
                apply_pin_response(hwnd, inner, resp);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let raw_client = lparam_to_client(lparam);
            let (_, inside) = inner.render.borrow().client_to_image_viewport(raw_client);
            if !inside {
                return LRESULT(0);
            }
            let (resp, menu_opt) = inner.delegate.borrow_mut().on_right_up();
            apply_pin_response(hwnd, inner, resp);
            if let Some(menu_state) = menu_opt {
                let loc = inner.locale.borrow();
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
            let resp = inner.delegate.borrow_mut().on_mouse_wheel(step_val, ctrl_down);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let mods = read_current_key_modifiers();
            let resp = inner.delegate.borrow_mut().on_key_down(vk, mods);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                let resp = inner.delegate.borrow_mut().on_char(ch);
                apply_pin_response(hwnd, inner, resp);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(cmd) = decode_pin_menu_command(wparam.0 & 0xFFFF) {
                let resp = inner.delegate.borrow_mut().on_menu_command(cmd);
                apply_pin_response(hwnd, inner, resp);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint / EndPaint 清除系统脏区并在 DirectComposition 表面提交最新帧
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            render_and_present(hwnd, inner);
            // SAFETY: 结束本次绘制周期
            unsafe {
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

fn apply_pin_response(hwnd: HWND, inner: &PinWindowInner, resp: PinResponse) {
    match resp {
        PinResponse::None => {
            if inner.render.borrow().needs_present {
                render_and_present(hwnd, inner);
            }
        }
        PinResponse::Repaint => {
            render_and_present(hwnd, inner);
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
    // SAFETY: 弹出四分区贴图右键菜单
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu.raw(),
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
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
    // SAFETY: 创建子菜单并交由 OwnedMenu 托管防泄露
    unsafe { CreatePopupMenu().ok().and_then(OwnedMenu::new) }
}

fn append_item(
    menu: &OwnedMenu,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    label: &str,
) {
    let w = to_wide_null(label);
    // SAFETY: 追加菜单项
    unsafe {
        let _ = AppendMenuW(menu.raw(), flags, id, as_pcwstr(&w));
    }
}

fn append_sep(menu: &OwnedMenu) {
    // SAFETY: 追加菜单分隔线
    unsafe {
        let _ = AppendMenuW(menu.raw(), MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn append_submenu(parent: &OwnedMenu, child: OwnedMenu, title: &str) {
    let w = to_wide_null(title);
    let child_raw = child.raw();
    // SAFETY: AppendMenuW(MF_POPUP) 成功时子菜单所有权移交给父菜单，需 forget(child) 避免双重销毁
    let ok = unsafe {
        AppendMenuW(
            parent.raw(),
            MF_POPUP | MF_STRING,
            child_raw.0 as usize,
            as_pcwstr(&w),
        )
        .is_ok()
    };
    if ok {
        forget(child);
    }
}
