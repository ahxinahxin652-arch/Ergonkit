//! Direct2D 1.1 / DirectWrite / DirectComposition 安全渲染抽象
//!
//! @description 将 D3D11、DXGI SwapChainForComposition、DirectComposition 与 Direct2D/DirectWrite 全部 unsafe FFI 收敛于平台层，
//!              对 ergonkit-ui 暴露纯 Safe 的 Canvas2D 绘制接口，并在销毁时强制调用 IDXGIDevice3::Trim() 归还 GPU 显存
//! @author Ahxin
//! @date 2026-12-28

use ergonkit_core::common::{DipRect, ErgonError, ErgonResult};
use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use crate::win32::raii::{as_pcwstr, to_wide_null};

/// 预乘/标准线性 sRGBA 颜色（0.0..=1.0）
///
/// @description 供 ergonkit-ui 主题与控件描述配色，完全独立于 Win32 类型
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl ColorRgba {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// 由 0..=255 RGB 与 0.0..=1.0 Alpha 构造颜色
    pub fn from_rgb_u8(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a,
        }
    }

    fn to_d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a,
        }
    }
}

/// 字体粗细枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontWeight {
    Regular,
    SemiBold,
    Bold,
}

/// 水平文本对齐
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Leading,
    Center,
    Trailing,
}

/// 文本绘制样式描述
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub size_dip: f32,
    pub weight: FontWeight,
    pub align: TextAlign,
    pub vcenter: bool,
    pub wrap: bool,
    pub color: ColorRgba,
}

/// 安全 2D 矢量与文字画布抽象（隔离 Direct2D / DirectWrite 底层细节）
///
/// @description ergonkit-ui 仅面向本接口编程，实现零 unsafe 与零 Win32 直接耦合
/// @author Ahxin
/// @date 2026-12-28
pub trait Canvas2D {
    fn clear(&mut self, color: ColorRgba);
    fn fill_rounded_rect(&mut self, rect: DipRect, radius: f32, color: ColorRgba);
    fn stroke_rounded_rect(&mut self, rect: DipRect, radius: f32, color: ColorRgba, width: f32);
    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: ColorRgba);
    fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: ColorRgba, width: f32);
    fn draw_text(&mut self, text: &str, rect: DipRect, style: TextStyle);
}

/// Direct2D + DirectComposition 硬件加速窗口渲染表面
///
/// @description 完整支持 Win11 Mica 透明合成与按需缩放；Drop 时主动释放渲染目标并调用 IDXGIDevice3::Trim() 归还显存
/// @author Ahxin
/// @date 2026-12-28
pub struct D2dWindowSurface {
    _d3d_device: ID3D11Device,
    dxgi_device: IDXGIDevice3,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    dwrite_factory: IDWriteFactory,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    target_bitmap: Option<ID2D1Bitmap1>,
    width_px: u32,
    height_px: u32,
    dpi: f32,
}

impl D2dWindowSurface {
    /// 为目标 Win32 窗口按需创建 Direct2D + DirectComposition 合成渲染管线
    pub fn create(hwnd: HWND, width_px: u32, height_px: u32, dpi: u32) -> ErgonResult<Self> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let dpi_f = (dpi.max(96)) as f32;

        let d3d_device = create_d3d11_device()?;
        let dxgi_device: IDXGIDevice3 = d3d_device
            .cast()
            .map_err(|e| ErgonError::Graphics(format!("查询 IDXGIDevice3 失败: {e}")))?;

        // SAFETY: 创建单线程 Direct2D 1.1 工厂
        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .map_err(|e| ErgonError::Graphics(format!("D2D1CreateFactory 失败: {e}")))?;

        // SAFETY: 绑定 D3D11/DXGI 设备创建 Direct2D 设备与上下文
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device) }
            .map_err(|e| ErgonError::Graphics(format!("ID2D1Factory1::CreateDevice 失败: {e}")))?;
        // SAFETY: 在当前 UI 线程创建无多线程锁开销的 DeviceContext
        let d2d_ctx = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .map_err(|e| ErgonError::Graphics(format!("CreateDeviceContext 失败: {e}")))?;

        // SAFETY: 创建共享 DirectWrite 字体排版工厂
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .map_err(|e| ErgonError::Graphics(format!("DWriteCreateFactory 失败: {e}")))?;

        // SAFETY: 获取 DXGI 适配器与工厂以创建支持 Premultiplied Alpha 的合成交换链
        let adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter() }
            .map_err(|e| ErgonError::Graphics(format!("GetAdapter 失败: {e}")))?;
        // SAFETY: 从适配器获取父级 IDXGIFactory2
        let dxgi_factory: IDXGIFactory2 = unsafe { adapter.GetParent() }
            .map_err(|e| ErgonError::Graphics(format!("获取 IDXGIFactory2 失败: {e}")))?;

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

        // SAFETY: 使用 D3D11 设备创建 DirectComposition 透明交换链
        let swap_chain = unsafe {
            dxgi_factory.CreateSwapChainForComposition(&d3d_device, &sc_desc, None)
        }
        .map_err(|e| ErgonError::Graphics(format!("CreateSwapChainForComposition 失败: {e}")))?;

        // SAFETY: 创建 DirectComposition 设备并绑定到目标 HWND，让 Win11 Mica 背景自然透出
        let dcomp_device: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device) }
            .map_err(|e| ErgonError::Graphics(format!("DCompositionCreateDevice 失败: {e}")))?;
        // SAFETY: hwnd 为有效窗口句柄，绑定到 DComp 合成目标
        let dcomp_target = unsafe { dcomp_device.CreateTargetForHwnd(hwnd, true) }
            .map_err(|e| ErgonError::Graphics(format!("CreateTargetForHwnd 失败: {e}")))?;
        // SAFETY: 创建根视觉节点并挂载交换链
        let dcomp_visual = unsafe { dcomp_device.CreateVisual() }
            .map_err(|e| ErgonError::Graphics(format!("CreateVisual 失败: {e}")))?;
        // SAFETY: 将交换链设为视觉节点内容并提交合成树
        unsafe {
            dcomp_visual
                .SetContent(&swap_chain)
                .map_err(|e| ErgonError::Graphics(format!("SetContent 失败: {e}")))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| ErgonError::Graphics(format!("SetRoot 失败: {e}")))?;
            dcomp_device
                .Commit()
                .map_err(|e| ErgonError::Graphics(format!("DComp Commit 失败: {e}")))?;
        }

        let mut surface = Self {
            _d3d_device: d3d_device,
            dxgi_device,
            _d2d_factory: d2d_factory,
            _d2d_device: d2d_device,
            d2d_ctx,
            dwrite_factory,
            dcomp_device,
            _dcomp_target: dcomp_target,
            _dcomp_visual: dcomp_visual,
            swap_chain,
            target_bitmap: None,
            width_px: w,
            height_px: h,
            dpi: dpi_f,
        };
        surface.bind_backbuffer()?;
        Ok(surface)
    }

    /// 调整渲染表面物理尺寸或 DPI（先解绑后台缓冲再 ResizeBuffers）
    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: u32) -> ErgonResult<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let dpi_f = (dpi.max(96)) as f32;
        if w == self.width_px && h == self.height_px && (dpi_f - self.dpi).abs() < 0.1 {
            return Ok(());
        }

        self.width_px = w;
        self.height_px = h;
        self.dpi = dpi_f;

        // 先解除对交换链后台缓冲的 Direct2D 引用
        // SAFETY: 释放目标位图前先清空 DeviceContext Target
        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        self.target_bitmap = None;

        // SAFETY: 全部引用已释放后调整交换链尺寸
        unsafe {
            self.swap_chain
                .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default())
                .map_err(|e| ErgonError::Graphics(format!("ResizeBuffers 失败: {e}")))?;
        }
        self.bind_backbuffer()
    }

    /// 执行一帧完整绘制并提交至桌面合成器
    pub fn render_frame(&mut self, draw_fn: impl FnOnce(&mut dyn Canvas2D)) -> ErgonResult<()> {
        // SAFETY: BeginDraw 与下方 EndDraw 严格配对调用
        unsafe {
            self.d2d_ctx.BeginDraw();
        }
        {
            let mut frame = D2dFrameCanvas {
                ctx: &self.d2d_ctx,
                dwrite: &self.dwrite_factory,
            };
            draw_fn(&mut frame);
        }
        // SAFETY: 结束本帧 Direct2D 命令录制并提交给交换链与 DComp
        unsafe {
            self.d2d_ctx
                .EndDraw(None, None)
                .map_err(|e| ErgonError::Graphics(format!("Direct2D EndDraw 失败: {e}")))?;
            let hr = self.swap_chain.Present(1, DXGI_PRESENT(0));
            if hr.is_err() {
                return Err(ErgonError::Graphics(format!(
                    "DXGI Present 失败: 0x{:08X}",
                    hr.0 as u32
                )));
            }
            let _ = self.dcomp_device.Commit();
        }
        Ok(())
    }

    /// 主动调用 IDXGIDevice3::Trim() 通知驱动回收暂存 GPU 显存
    pub fn trim_gpu_memory(&self) {
        // SAFETY: IDXGIDevice3::Trim 为线程安全的显存回收提示接口
        unsafe {
            self.dxgi_device.Trim();
        }
    }

    fn bind_backbuffer(&mut self) -> ErgonResult<()> {
        // SAFETY: 获取交换链第 0 号后台缓冲 IDXGISurface
        let dxgi_surface: IDXGISurface = unsafe { self.swap_chain.GetBuffer(0) }
            .map_err(|e| ErgonError::Graphics(format!("SwapChain::GetBuffer 失败: {e}")))?;

        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: self.dpi,
            dpiY: self.dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: Default::default(),
        };

        // SAFETY: 基于交换链后台缓冲创建 Direct2D 渲染目标位图并设为当前目标
        let bitmap = unsafe {
            self.d2d_ctx
                .CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&props))
        }
        .map_err(|e| ErgonError::Graphics(format!("CreateBitmapFromDxgiSurface 失败: {e}")))?;

        // SAFETY: 将目标位图绑定到 DeviceContext 并同步 DPI
        unsafe {
            self.d2d_ctx.SetTarget(&bitmap);
            self.d2d_ctx.SetDpi(self.dpi, self.dpi);
        }
        self.target_bitmap = Some(bitmap);
        Ok(())
    }
}

impl Drop for D2dWindowSurface {
    fn drop(&mut self) {
        // SAFETY: 销毁渲染表面前先解除 Target 绑定并强制 Trim 回收 GPU 显存
        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        self.target_bitmap = None;
        self.trim_gpu_memory();
    }
}

struct D2dFrameCanvas<'a> {
    ctx: &'a ID2D1DeviceContext,
    dwrite: &'a IDWriteFactory,
}

impl Canvas2D for D2dFrameCanvas<'_> {
    fn clear(&mut self, color: ColorRgba) {
        let d2d = color.to_d2d();
        // SAFETY: 处于 BeginDraw / EndDraw 之间调用 Clear
        unsafe {
            self.ctx.Clear(Some(&d2d));
        }
    }

    fn fill_rounded_rect(&mut self, rect: DipRect, radius: f32, color: ColorRgba) {
        // SAFETY: 创建临时纯色画刷并填充抗锯齿圆角矩形，COM 指针随作用域自动 Drop
        unsafe {
            if let Ok(brush) = self.ctx.CreateSolidColorBrush(&color.to_d2d(), None) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: to_d2d_rect(rect),
                    radiusX: radius,
                    radiusY: radius,
                };
                self.ctx.FillRoundedRectangle(&rr, &brush);
            }
        }
    }

    fn stroke_rounded_rect(&mut self, rect: DipRect, radius: f32, color: ColorRgba, width: f32) {
        // SAFETY: 创建临时纯色画刷描边圆角矩形
        unsafe {
            if let Ok(brush) = self.ctx.CreateSolidColorBrush(&color.to_d2d(), None) {
                let rr = D2D1_ROUNDED_RECT {
                    rect: to_d2d_rect(rect),
                    radiusX: radius,
                    radiusY: radius,
                };
                self.ctx.DrawRoundedRectangle(&rr, &brush, width, None);
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: ColorRgba) {
        let rect = DipRect::new(cx - radius, cy - radius, cx + radius, cy + radius);
        self.fill_rounded_rect(rect, radius, color);
    }

    fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: ColorRgba, width: f32) {
        let half = (width.max(0.5)) * 0.5;
        let rect = if (x1 - x2).abs() <= 0.01 {
            D2D_RECT_F {
                left: x1 - half,
                top: y1.min(y2),
                right: x1 + half,
                bottom: y1.max(y2),
            }
        } else {
            D2D_RECT_F {
                left: x1.min(x2),
                top: y1 - half,
                right: x1.max(x2),
                bottom: y1 + half,
            }
        };
        // SAFETY: 使用纯色画刷填充像素对齐分割线，COM 画刷随作用域自动释放
        unsafe {
            if let Ok(brush) = self.ctx.CreateSolidColorBrush(&color.to_d2d(), None) {
                self.ctx.FillRectangle(&rect, &brush);
            }
        }
    }

    fn draw_text(&mut self, text: &str, rect: DipRect, style: TextStyle) {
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

        // SAFETY: 使用 DirectWrite 创建文本格式并绘制抗锯齿文本，全部 COM 对象随作用域释放
        unsafe {
            let format = match self.dwrite.CreateTextFormat(
                as_pcwstr(&family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size_dip,
                as_pcwstr(&locale),
            ) {
                Ok(fmt) => fmt,
                Err(_) => return,
            };

            let h_align = match style.align {
                TextAlign::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
            };
            let _ = format.SetTextAlignment(h_align);
            let _ = format.SetParagraphAlignment(if style.vcenter {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            let _ = format.SetWordWrapping(if style.wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });

            if let Ok(brush) = self.ctx.CreateSolidColorBrush(&style.color.to_d2d(), None) {
                let d2d_rect = to_d2d_rect(rect);
                self.ctx.DrawText(
                    &utf16,
                    &format,
                    &d2d_rect,
                    &brush,
                    Default::default(),
                    Default::default(),
                );
            }
        }
    }
}

fn to_d2d_rect(r: DipRect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn create_d3d11_device() -> ErgonResult<ID3D11Device> {
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device: Option<ID3D11Device> = None;

    // 优先创建硬件加速 D3D11 设备，RDP 或无 GPU 环境自动降级 WARP 软件光栅
    // SAFETY: D3D11CreateDevice 按标准参数创建启用 BGRA 互操作的设备
    let hw = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    };
    if hw.is_ok() {
        if let Some(dev) = device {
            return Ok(dev);
        }
    }

    // SAFETY: 硬件设备创建失败时优雅降级至 WARP 兼容渲染设备
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .map_err(|e| ErgonError::Graphics(format!("D3D11CreateDevice(WARP) 失败: {e}")))?;
    }
    device.ok_or_else(|| ErgonError::Graphics(String::from("D3D11 设备返回空指针")))
}
