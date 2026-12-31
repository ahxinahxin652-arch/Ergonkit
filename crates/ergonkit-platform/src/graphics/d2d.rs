//! Direct2D 1.0 / DirectWrite 轻量软件渲染抽象与共享 Canvas2D 适配层
//!
//! @description 采用 ID2D1HwndRenderTarget(D2D1_RENDER_TARGET_TYPE_SOFTWARE) 与画刷/字体格式缓存，
//!              并为设置窗、截图遮罩与贴图悬浮工具栏提供统一的零 unsafe Canvas2D 矢量绘制接口
//! @author Ahxin
//! @date 2026-12-29

use std::collections::HashMap;

use ergonkit_core::common::{DipRect, ErgonError, ErgonResult};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::Vector2;

use crate::win32::raii::{as_pcwstr, to_wide_null};

/// 线性 sRGBA 颜色（0.0..=1.0）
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

    pub(crate) fn to_d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a,
        }
    }
}

/// 字体粗细枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Regular,
    SemiBold,
    Bold,
}

/// 水平文本对齐
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

/// DirectWrite 字体族选择（1 字节枚举键，零堆分配）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TextFontFamily {
    SystemUi,
    MicrosoftYaHei,
}

/// 文本排版格式缓存键（按字号 0.1 DIP 量化 + 字体族/字重/对齐/换行组合去重）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TextFormatKey {
    family: TextFontFamily,
    size_tenths: u16,
    weight: FontWeight,
    align: TextAlign,
    vcenter: bool,
    wrap: bool,
}

impl TextFormatKey {
    fn from_style(style: TextStyle, family: TextFontFamily) -> Self {
        Self {
            family,
            size_tenths: (style.size_dip * 10.0).round().clamp(10.0, 2000.0) as u16,
            weight: style.weight,
            align: style.align,
            vcenter: style.vcenter,
            wrap: style.wrap,
        }
    }
}

/// 跨渲染目标复用的 DirectWrite 字体格式缓存表与 UTF-16 临时缓冲（消除每帧重复 COM 与堆分配）
///
/// @description 统一服务于设置窗、截图遮罩与贴图悬浮工具栏，支持按语言动态刷新排版区域，销毁窗口时一并释放
/// @author Ahxin
/// @date 2026-12-29
pub(crate) struct TextFormatCache {
    entries: HashMap<TextFormatKey, IDWriteTextFormat>,
    utf16_scratch: Vec<u16>,
    locale_wide: Vec<u16>,
}

impl TextFormatCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::with_capacity(16),
            utf16_scratch: Vec::with_capacity(64),
            locale_wide: to_wide_null("zh-CN"),
        }
    }

    /// 按当前激活语言切换 DirectWrite 排版区域标签，仅在变更时清空旧语言缓存释放 COM 对象
    pub(crate) fn set_locale(&mut self, bcp47: &str) {
        let next = to_wide_null(bcp47);
        if self.locale_wide != next {
            self.locale_wide = next;
            self.entries.clear();
        }
    }

    /// 复用内部缓冲将 UTF-8 字符串编码为 UTF-16，消除每次 draw_text 的临时 Vec 堆分配
    pub(crate) fn encode_utf16(&mut self, text: &str) -> &[u16] {
        self.utf16_scratch.clear();
        self.utf16_scratch.extend(text.encode_utf16());
        &self.utf16_scratch
    }

    pub(crate) fn get_or_create(
        &mut self,
        dwrite: &IDWriteFactory,
        style: TextStyle,
    ) -> Option<IDWriteTextFormat> {
        self.get_or_create_with_family(dwrite, style, TextFontFamily::SystemUi)
    }

    pub(crate) fn get_or_create_with_family(
        &mut self,
        dwrite: &IDWriteFactory,
        style: TextStyle,
        font_family: TextFontFamily,
    ) -> Option<IDWriteTextFormat> {
        let key = TextFormatKey::from_style(style, font_family);
        if let Some(cached) = self.entries.get(&key) {
            return Some(cached.clone());
        }

        let family = match font_family {
            TextFontFamily::SystemUi => to_wide_null("Segoe UI Variable Text"),
            TextFontFamily::MicrosoftYaHei => to_wide_null("Microsoft YaHei"),
        };
        let weight = match style.weight {
            FontWeight::Regular => DWRITE_FONT_WEIGHT_NORMAL,
            FontWeight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            FontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
        };

        // SAFETY: 按需创建并缓存 IDWriteTextFormat，后续帧直接复用零重复分配
        let format = unsafe {
            let fmt = dwrite
                .CreateTextFormat(
                    as_pcwstr(&family),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    f32::from(key.size_tenths) / 10.0,
                    as_pcwstr(&self.locale_wide),
                )
                .ok()?;

            let h_align = match style.align {
                TextAlign::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
            };
            let _ = fmt.SetTextAlignment(h_align);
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
            // 单行不换行文本强制启用字符级省略号裁切，彻底杜绝超长分组名/文件名溢出控件宽度
            if !style.wrap {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let ellipsis = dwrite.CreateEllipsisTrimmingSign(&fmt).ok();
                let _ = fmt.SetTrimming(&trimming, ellipsis.as_ref());
            }
            fmt
        };

        self.entries.insert(key, format.clone());
        Some(format)
    }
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
    fn stroke_ellipse(&mut self, rect: DipRect, color: ColorRgba, width: f32);
    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: ColorRgba);
    fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: ColorRgba, width: f32);
    fn draw_text(&mut self, text: &str, rect: DipRect, style: TextStyle);
}

/// 面向任意 `ID2D1RenderTarget` 的共享 `Canvas2D` 实现（支持坐标系平移偏移）
///
/// @description 让设置窗、截图遮罩浮层与独立分层工具栏共用同一套 Direct2D 绘制与字体缓存路径
/// @author Ahxin
/// @date 2026-12-29
pub(crate) struct D2dRtCanvas<'a> {
    pub(crate) rt: &'a ID2D1RenderTarget,
    pub(crate) brush: &'a ID2D1SolidColorBrush,
    pub(crate) dwrite: &'a IDWriteFactory,
    pub(crate) text_formats: &'a mut TextFormatCache,
    pub(crate) offset_x: f32,
    pub(crate) offset_y: f32,
}

impl D2dRtCanvas<'_> {
    fn set_brush_color(&self, color: ColorRgba) {
        let d2d = color.to_d2d();
        // SAFETY: 复用单支 ID2D1SolidColorBrush 原地修改颜色，零堆分配
        unsafe {
            self.brush.SetColor(&d2d);
        }
    }

    fn shift_rect(&self, r: DipRect) -> D2D_RECT_F {
        D2D_RECT_F {
            left: r.left + self.offset_x,
            top: r.top + self.offset_y,
            right: r.right + self.offset_x,
            bottom: r.bottom + self.offset_y,
        }
    }
}

impl Canvas2D for D2dRtCanvas<'_> {
    fn clear(&mut self, color: ColorRgba) {
        let d2d = color.to_d2d();
        // SAFETY: 处于 BeginDraw / EndDraw 之间调用 Clear
        unsafe {
            self.rt.Clear(Some(&d2d));
        }
    }

    fn fill_rounded_rect(&mut self, rect: DipRect, radius: f32, color: ColorRgba) {
        self.set_brush_color(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: self.shift_rect(rect),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: 使用预分配复用画刷填充抗锯齿圆角矩形
        unsafe {
            self.rt.FillRoundedRectangle(&rr, self.brush);
        }
    }

    fn stroke_rounded_rect(&mut self, rect: DipRect, radius: f32, color: ColorRgba, width: f32) {
        self.set_brush_color(color);
        let rr = D2D1_ROUNDED_RECT {
            rect: self.shift_rect(rect),
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: 使用预分配复用画刷描边圆角矩形
        unsafe {
            self.rt.DrawRoundedRectangle(&rr, self.brush, width, None);
        }
    }

    fn stroke_ellipse(&mut self, rect: DipRect, color: ColorRgba, width: f32) {
        self.set_brush_color(color);
        let cx = (rect.left + rect.right) * 0.5 + self.offset_x;
        let cy = (rect.top + rect.bottom) * 0.5 + self.offset_y;
        let ellipse = D2D1_ELLIPSE {
            point: Vector2::new(cx, cy),
            radiusX: rect.width() * 0.5,
            radiusY: rect.height() * 0.5,
        };
        // SAFETY: 使用预分配复用画刷描边抗锯齿椭圆
        unsafe {
            self.rt.DrawEllipse(&ellipse, self.brush, width, None);
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: ColorRgba) {
        let rect = DipRect::new(cx - radius, cy - radius, cx + radius, cy + radius);
        self.fill_rounded_rect(rect, radius, color);
    }

    fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, color: ColorRgba, width: f32) {
        self.set_brush_color(color);
        // SAFETY: 使用复用画刷绘制抗锯齿直线
        unsafe {
            self.rt.DrawLine(
                Vector2::new(x1 + self.offset_x, y1 + self.offset_y),
                Vector2::new(x2 + self.offset_x, y2 + self.offset_y),
                self.brush,
                width,
                None,
            );
        }
    }

    fn draw_text(&mut self, text: &str, rect: DipRect, style: TextStyle) {
        if text.is_empty() {
            return;
        }
        let Some(format) = self.text_formats.get_or_create(self.dwrite, style) else {
            return;
        };
        self.set_brush_color(style.color);
        let d2d_rect = self.shift_rect(rect);
        let utf16 = self.text_formats.encode_utf16(text);
        let draw_opts = if style.wrap {
            D2D1_DRAW_TEXT_OPTIONS_NONE
        } else {
            D2D1_DRAW_TEXT_OPTIONS_CLIP
        };
        // SAFETY: format 来自缓存、utf16 借用复用临时缓冲且 brush 为复用纯色画刷，单行文本附带硬件裁剪防越界
        unsafe {
            self.rt.DrawText(
                utf16,
                &format,
                &d2d_rect,
                self.brush,
                draw_opts,
                Default::default(),
            );
        }
    }
}

/// 轻量纯软件 Direct2D 窗口渲染表面（零 D3D11 硬件驱动映射、零每帧 COM 重复分配）
///
/// @description 内部复用单支 ID2D1SolidColorBrush 与有限 IDWriteTextFormat 缓存表，Drop 时一次性释放所有渲染资源
/// @author Ahxin
/// @date 2026-12-28
pub struct D2dWindowSurface {
    _d2d_factory: ID2D1Factory,
    render_target: ID2D1HwndRenderTarget,
    brush: ID2D1SolidColorBrush,
    dwrite_factory: IDWriteFactory,
    text_formats: TextFormatCache,
    width_px: u32,
    height_px: u32,
    dpi: f32,
}

impl D2dWindowSurface {
    /// 为目标 Win32 窗口创建轻量软件 Direct2D + DirectWrite 渲染表面
    pub fn create(hwnd: HWND, width_px: u32, height_px: u32, dpi: u32) -> ErgonResult<Self> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let dpi_f = (dpi.max(96)) as f32;

        // SAFETY: 创建单线程 Direct2D 1.0 工厂（纯软件渲染路径，不加载 D3D11/DXGI 硬件驱动）
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .map_err(|e| ErgonError::Graphics(format!("D2D1CreateFactory 失败: {e}")))?;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi_f,
            dpiY: dpi_f,
            usage: Default::default(),
            minLevel: Default::default(),
        };

        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: w,
                height: h,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };

        // SAFETY: hwnd 为有效窗口句柄，创建纯软件 HwndRenderTarget 渲染目标
        let render_target = unsafe { d2d_factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) }
            .map_err(|e| ErgonError::Graphics(format!("CreateHwndRenderTarget 失败: {e}")))?;

        // SAFETY: 预创建单支可复用纯色画刷，后续仅通过 SetColor 切换颜色，彻底消除每帧 COM 分配
        let brush = unsafe {
            render_target.CreateSolidColorBrush(&ColorRgba::TRANSPARENT.to_d2d(), None)
        }
        .map_err(|e| ErgonError::Graphics(format!("CreateSolidColorBrush 失败: {e}")))?;

        // SAFETY: 创建共享 DirectWrite 字体排版工厂
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                .map_err(|e| ErgonError::Graphics(format!("DWriteCreateFactory 失败: {e}")))?;

        Ok(Self {
            _d2d_factory: d2d_factory,
            render_target,
            brush,
            dwrite_factory,
            text_formats: TextFormatCache::new(),
            width_px: w,
            height_px: h,
            dpi: dpi_f,
        })
    }

    /// 切换 DirectWrite 排版区域标签（语言热切换时确保简/繁/日/韩字形各自准确）
    pub fn set_locale(&mut self, bcp47: &str) {
        self.text_formats.set_locale(bcp47);
    }

    /// 调整渲染表面物理尺寸与 DPI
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

        let new_size = D2D_SIZE_U {
            width: w,
            height: h,
        };
        // SAFETY: 在主 UI 线程上调整软件渲染目标尺寸并同步 PerMonitorV2 DPI
        unsafe {
            self.render_target
                .Resize(&new_size)
                .map_err(|e| ErgonError::Graphics(format!("HwndRenderTarget::Resize 失败: {e}")))?;
            self.render_target.SetDpi(dpi_f, dpi_f);
        }
        Ok(())
    }

    /// 执行一帧完整绘制并提交至窗口客户区
    pub fn render_frame(&mut self, draw_fn: impl FnOnce(&mut dyn Canvas2D)) -> ErgonResult<()> {
        // SAFETY: BeginDraw 与下方 EndDraw 严格配对调用
        unsafe {
            self.render_target.BeginDraw();
        }
        {
            let mut frame = D2dRtCanvas {
                rt: &self.render_target,
                brush: &self.brush,
                dwrite: &self.dwrite_factory,
                text_formats: &mut self.text_formats,
                offset_x: 0.0,
                offset_y: 0.0,
            };
            draw_fn(&mut frame);
        }
        // SAFETY: 结束本帧绘制并提交至窗口
        unsafe {
            self.render_target
                .EndDraw(None, None)
                .map_err(|e| ErgonError::Graphics(format!("Direct2D EndDraw 失败: {e}")))?;
        }
        Ok(())
    }
}
