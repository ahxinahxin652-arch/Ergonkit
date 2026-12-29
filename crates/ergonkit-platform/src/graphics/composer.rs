//! 截图标注矢量图元共享渲染器与离屏 WIC 高清位图合成器
//!
//! @description 统一复用同一套 Direct2D + DirectWrite 图元绘制逻辑（矩形/椭圆/箭头多边形/自由曲线/序号圆章/文字），
//!              同时服务于全屏遮罩实时预览与完成导出时的 WIC 离屏 1:1 像素无损合成
//! @author Ahxin
//! @date 2026-12-28

use std::ptr;

use ergonkit_core::common::{ErgonError, ErgonResult, PhysicalPoint, PhysicalRect};
use ergonkit_core::screenshot::{
    compute_arrow_geometry, AnnotationItem, BgraImage, PixelRgb,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGR, IWICImagingFactory,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows_numerics::Vector2;

use crate::win32::raii::{as_pcwstr, to_wide_null};

/// 在任意 Direct2D `ID2D1RenderTarget`（96 DPI 1:1 物理像素空间）上绘制单条非马赛克标注图元
///
/// `origin` 为目标画布左上角对应的虚拟桌面物理坐标（全屏遮罩为虚拟桌面左上角，导出裁切图为选区左上角）
pub fn draw_annotation_item_on_rt(
    factory: &ID2D1Factory,
    dwrite: &IDWriteFactory,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    origin: PhysicalPoint,
    item: &AnnotationItem,
) {
    let ox = origin.x as f32;
    let oy = origin.y as f32;

    match item {
        AnnotationItem::Rect {
            rect,
            color,
            stroke_px,
        } => {
            set_brush(brush, *color, 1.0);
            let r = D2D_RECT_F {
                left: rect.left as f32 - ox,
                top: rect.top as f32 - oy,
                right: rect.right as f32 - ox,
                bottom: rect.bottom as f32 - oy,
            };
            // SAFETY: rt 与 brush 属于同一 Direct2D 工厂且处于 BeginDraw/EndDraw 之间
            unsafe {
                rt.DrawRectangle(&r, brush, *stroke_px, None);
            }
        }
        AnnotationItem::Ellipse {
            rect,
            color,
            stroke_px,
        } => {
            set_brush(brush, *color, 1.0);
            let cx = (rect.left + rect.right) as f32 * 0.5 - ox;
            let cy = (rect.top + rect.bottom) as f32 * 0.5 - oy;
            let ellipse = D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: (rect.width() as f32) * 0.5,
                radiusY: (rect.height() as f32) * 0.5,
            };
            // SAFETY: 绘制抗锯齿椭圆框
            unsafe {
                rt.DrawEllipse(&ellipse, brush, *stroke_px, None);
            }
        }
        AnnotationItem::Arrow {
            start,
            end,
            color,
            stroke_px,
        } => {
            let Some(geo) = compute_arrow_geometry(*start, *end, *stroke_px) else {
                return;
            };
            set_brush(brush, *color, 1.0);
            // SAFETY: 绘制箭杆抗锯齿直线 + 填充实心箭头三角形路径
            unsafe {
                rt.DrawLine(
                    Vector2::new(start.x as f32 - ox, start.y as f32 - oy),
                    Vector2::new(geo.shaft_end.0 - ox, geo.shaft_end.1 - oy),
                    brush,
                    *stroke_px,
                    None,
                );
                if let Ok(path) = factory.CreatePathGeometry() {
                    if let Ok(sink) = path.Open() {
                        sink.BeginFigure(
                            Vector2::new(geo.tip.0 - ox, geo.tip.1 - oy),
                            D2D1_FIGURE_BEGIN_FILLED,
                        );
                        let pts = [
                            Vector2::new(geo.wing_left.0 - ox, geo.wing_left.1 - oy),
                            Vector2::new(geo.wing_right.0 - ox, geo.wing_right.1 - oy),
                        ];
                        sink.AddLines(&pts);
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        if sink.Close().is_ok() {
                            rt.FillGeometry(&path, brush, None);
                        }
                    }
                }
            }
        }
        AnnotationItem::Freehand {
            points,
            color,
            stroke_px,
        } => {
            if points.len() < 2 {
                return;
            }
            set_brush(brush, *color, 1.0);
            for pair in points.windows(2) {
                let p0 = pair[0];
                let p1 = pair[1];
                // SAFETY: 逐段绘制平滑手绘轨迹并补齐圆润关节圆点
                unsafe {
                    rt.DrawLine(
                        Vector2::new(p0.x as f32 - ox, p0.y as f32 - oy),
                        Vector2::new(p1.x as f32 - ox, p1.y as f32 - oy),
                        brush,
                        *stroke_px,
                        None,
                    );
                    let joint = D2D1_ELLIPSE {
                        point: Vector2::new(p1.x as f32 - ox, p1.y as f32 - oy),
                        radiusX: *stroke_px * 0.45,
                        radiusY: *stroke_px * 0.45,
                    };
                    rt.FillEllipse(&joint, brush);
                }
            }
        }
        AnnotationItem::Mosaic { .. } => {
            // 马赛克直接作用于底图像素网格，不在此矢量层绘制
        }
        AnnotationItem::StepBadge {
            center,
            number,
            color,
            radius_px,
        } => {
            let cx = center.x as f32 - ox;
            let cy = center.y as f32 - oy;
            let ellipse = D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: *radius_px,
                radiusY: *radius_px,
            };
            // SAFETY: 绘制白边实心序号气泡与居中加粗数字
            unsafe {
                set_brush(brush, *color, 1.0);
                rt.FillEllipse(&ellipse, brush);
                set_brush(brush, PixelRgb::new(255, 255, 255), 0.95);
                rt.DrawEllipse(&ellipse, brush, 2.0, None);

                let text_col = if is_light_color(*color) {
                    PixelRgb::new(20, 22, 26)
                } else {
                    PixelRgb::new(255, 255, 255)
                };
                draw_simple_text(
                    dwrite,
                    rt,
                    brush,
                    &number.to_string(),
                    D2D_RECT_F {
                        left: cx - *radius_px,
                        top: cy - *radius_px,
                        right: cx + *radius_px,
                        bottom: cy + *radius_px,
                    },
                    (*radius_px * 1.15).max(12.0),
                    true,
                    true,
                    text_col,
                );
            }
        }
        AnnotationItem::Text {
            anchor,
            text,
            color,
            font_size_px,
        } => {
            if text.is_empty() {
                return;
            }
            let x = anchor.x as f32 - ox;
            let y = anchor.y as f32 - oy;
            let shadow_rect = D2D_RECT_F {
                left: x + 1.2,
                top: y + 1.2,
                right: x + 2401.2,
                bottom: y + 401.2,
            };
            let main_rect = D2D_RECT_F {
                left: x,
                top: y,
                right: x + 2400.0,
                bottom: y + 400.0,
            };
            // 先绘柔和暗投影保证浅色底图上白色/亮色文字依然锐利可读
            draw_simple_text(
                dwrite,
                rt,
                brush,
                text,
                shadow_rect,
                *font_size_px,
                false,
                false,
                PixelRgb::new(0, 0, 0),
            );
            draw_simple_text(
                dwrite,
                rt,
                brush,
                text,
                main_rect,
                *font_size_px,
                false,
                false,
                *color,
            );
        }
    }
}

/// 将单张 `BgraImage` 与全部马赛克/矢量/文字标注离屏 1:1 合成为最终导出 `BgraImage`
///
/// @description 同时服务于截图选区导出与桌面贴图带标注导出；无任何标注时零 WIC/Direct2D 开销直接返回克隆
/// @author Ahxin
/// @date 2026-12-29
pub fn compose_annotated_image(
    base: &BgraImage,
    items: &[AnnotationItem],
) -> ErgonResult<BgraImage> {
    compose_annotated_in_place(base.clone(), items)
}

/// 将冻结虚拟桌面选区与全部马赛克/矢量/文字标注离屏 1:1 合成为最终导出 `BgraImage`
pub fn compose_selection_image(
    frozen_desktop: &BgraImage,
    selection: PhysicalRect,
    items: &[AnnotationItem],
) -> ErgonResult<BgraImage> {
    let cropped = frozen_desktop
        .crop_virtual(selection)
        .ok_or_else(|| ErgonError::Graphics(String::from("选区超出冻结桌面范围")))?;
    compose_annotated_in_place(cropped, items)
}

fn compose_annotated_in_place(
    mut cropped: BgraImage,
    items: &[AnnotationItem],
) -> ErgonResult<BgraImage> {
    if items.is_empty() {
        return Ok(cropped);
    }

    // 1. 先按时间顺序施加所有马赛克笔画
    for item in items {
        if let AnnotationItem::Mosaic {
            points,
            brush_radius_px,
            block_px,
        } = item
        {
            cropped.apply_mosaic_stroke(points, *brush_radius_px, *block_px);
        }
    }

    let has_vector_items = items
        .iter()
        .any(|i| !matches!(i, AnnotationItem::Mosaic { .. }));
    if !has_vector_items {
        return Ok(cropped);
    }

    // 2. 使用 WIC 内存位图 + Direct2D 软件离屏 RenderTarget 绘制所有矢量与文字标注
    // SAFETY: 在当前 STA 线程创建临时 WIC 位图与 Direct2D 离屏目标，渲染完毕即刻拷回并自动 Drop
    unsafe {
        let wic_factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| ErgonError::Graphics(format!("WIC 工厂创建失败: {e}")))?;

        // GUID_WICPixelFormat32bppBGR 与 DXGI_FORMAT_B8G8R8A8_UNORM + D2D1_ALPHA_MODE_IGNORE 严格匹配 4 字节步长
        let wic_bitmap = wic_factory
            .CreateBitmapFromMemory(
                cropped.width,
                cropped.height,
                &GUID_WICPixelFormat32bppBGR,
                cropped.stride(),
                &cropped.pixels,
            )
            .map_err(|e| ErgonError::Graphics(format!("CreateBitmapFromMemory 失败: {e}")))?;

        let d2d_factory: ID2D1Factory =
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

        let rt = d2d_factory
            .CreateWicBitmapRenderTarget(&wic_bitmap, &rt_props)
            .map_err(|e| ErgonError::Graphics(format!("CreateWicBitmapRenderTarget 失败: {e}")))?;

        let zero_col = D2D1_COLOR_F {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let brush = rt
            .CreateSolidColorBrush(&zero_col, None)
            .map_err(|e| ErgonError::Graphics(format!("CreateSolidColorBrush 失败: {e}")))?;

        rt.BeginDraw();
        let origin = cropped.origin;
        for item in items {
            draw_annotation_item_on_rt(&d2d_factory, &dwrite, &rt, &brush, origin, item);
        }
        rt.EndDraw(None, None)
            .map_err(|e| ErgonError::Graphics(format!("离屏合成 EndDraw 失败: {e}")))?;

        wic_bitmap
            .CopyPixels(ptr::null(), cropped.stride(), &mut cropped.pixels)
            .map_err(|e| ErgonError::Graphics(format!("WIC CopyPixels 失败: {e}")))?;
    }

    for px in cropped.pixels.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Ok(cropped)
}

fn set_brush(brush: &ID2D1SolidColorBrush, rgb: PixelRgb, alpha: f32) {
    let c = D2D1_COLOR_F {
        r: f32::from(rgb.r) / 255.0,
        g: f32::from(rgb.g) / 255.0,
        b: f32::from(rgb.b) / 255.0,
        a: alpha,
    };
    // SAFETY: 原地更新复用画刷颜色
    unsafe {
        brush.SetColor(&c);
    }
}

fn is_light_color(rgb: PixelRgb) -> bool {
    let lum = 0.299 * f32::from(rgb.r) + 0.587 * f32::from(rgb.g) + 0.114 * f32::from(rgb.b);
    lum > 185.0
}

#[allow(clippy::too_many_arguments)]
fn draw_simple_text(
    dwrite: &IDWriteFactory,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    rect: D2D_RECT_F,
    size_px: f32,
    center: bool,
    bold: bool,
    color: PixelRgb,
) {
    let family = to_wide_null("Segoe UI Variable Text");
    let locale = to_wide_null("zh-CN");
    let utf16: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: 使用 DirectWrite 渲染清晰抗锯齿标注文字
    unsafe {
        let Ok(fmt) = dwrite.CreateTextFormat(
            as_pcwstr(&family),
            None,
            if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            },
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_px,
            as_pcwstr(&locale),
        ) else {
            return;
        };
        let _ = fmt.SetTextAlignment(if center {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        });
        let _ = fmt.SetParagraphAlignment(if center {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        } else {
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        });
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        set_brush(brush, color, 1.0);
        rt.DrawText(
            &utf16,
            &fmt,
            &rect,
            brush,
            Default::default(),
            Default::default(),
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::graphics::{encode_png_bytes, snapshot_visible_window_bounds};
    use crate::win32::{enumerate_monitors, ComGuard};

    #[test]
    fn offscreen_d2d_wic_composer_and_png_encoder_work_end_to_end() {
        let _com = ComGuard::init_sta().ok();
        let base = BgraImage::new_opaque_black(PhysicalPoint::new(0, 0), 200, 120).unwrap();
        let items = vec![
            AnnotationItem::Rect {
                rect: PhysicalRect::new(10, 10, 180, 100),
                color: PixelRgb::new(255, 59, 48),
                stroke_px: 4.0,
            },
            AnnotationItem::Arrow {
                start: PhysicalPoint::new(20, 20),
                end: PhysicalPoint::new(150, 80),
                color: PixelRgb::new(10, 132, 255),
                stroke_px: 4.0,
            },
            AnnotationItem::StepBadge {
                center: PhysicalPoint::new(60, 60),
                number: 1,
                color: PixelRgb::new(52, 199, 89),
                radius_px: 14.0,
            },
            AnnotationItem::Text {
                anchor: PhysicalPoint::new(30, 85),
                text: String::from("Ergonkit 截图测试"),
                color: PixelRgb::new(255, 255, 255),
                font_size_px: 18.0,
            },
        ];

        let composed =
            compose_selection_image(&base, PhysicalRect::new(0, 0, 200, 120), &items).unwrap();
        assert_eq!(composed.width, 200);
        assert_eq!(composed.height, 120);
        // 矩形边线 (10, 50) 处像素已由黑底变为红色
        let border_px = composed.pixel_at_local(10, 50).unwrap();
        assert!(border_px.r > 200);

        let png = encode_png_bytes(&composed).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() > 100);
    }

    #[test]
    fn live_desktop_monitors_and_gdi_capture_succeed_under_budget() {
        let monitors = enumerate_monitors();
        assert!(!monitors.is_empty());
        let vbounds = ergonkit_core::common::virtual_desktop_bounds(&monitors);
        let captured = crate::graphics::capture_virtual_desktop_gdi(vbounds).unwrap();
        assert_eq!(captured.width as i32, vbounds.width());
        assert_eq!(captured.height as i32, vbounds.height());
        let windows = snapshot_visible_window_bounds(None);
        assert!(!windows.is_empty());
    }
}
