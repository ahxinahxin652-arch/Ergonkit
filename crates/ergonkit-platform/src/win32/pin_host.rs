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
use ergonkit_core::screenshot::{
    AnnotationItem, BgraImage, PinShadowInsets, PIN_DIR_DOWN, PIN_DIR_LEFT, PIN_DIR_RIGHT,
    PIN_DIR_UP, PIN_SHADOW_BOTTOM_PX, PIN_SHADOW_SIDE_PX, PIN_SHADOW_TOP_PX,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Factory, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionEffectGroup, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::IDWriteFactory;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGISwapChain1, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRectRgn, DeleteObject, EndPaint, EnumDisplaySettingsW, InvalidateRect,
    SetWindowRgn, DEVMODEW, ENUM_CURRENT_SETTINGS, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DOWN, VK_LEFT, VK_MENU,
    VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BeginDeferWindowPos, CreatePopupMenu, CreateWindowExW, DeferWindowPos,
    DefWindowProcW, DestroyWindow, EndDeferWindowPos, GetCursorPos, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PeekMessageW, PostMessageW, RegisterClassExW, SetCursor, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu, CS_DBLCLKS,
    GWLP_USERDATA, IDC_ARROW, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER,
    SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WHEEL_DELTA, WM_CHAR,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
    WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows_numerics::Matrix3x2;

use super::clock::SystemClock;
use super::overlay_host::{read_current_key_modifiers, KeyModifiers, OverlayCursor};
use super::raii::{as_pcwstr, to_wide_null, OwnedMenu};
use crate::graphics::d2d::TextFormatCache;
use crate::graphics::{
    bind_swap_chain_target, draw_annotation_item_on_rt, prompt_and_save_png,
    shared_dcomp_active_refs, write_image_to_clipboard, ColorRgba, FontWeight, SharedDCompLease,
    TextAlign, TextStyle,
};

const PIN_HUD_TIMER_ID: usize = 9101;
const PIN_DRAG_FLUSH_TIMER_ID: usize = 9102;
const PIN_KEY_MOVE_TIMER_ID: usize = 9103;

const SHADOW_TEX_CORE: usize = 32;
const SHADOW_CORNER_INSET: f32 = 14.0;
const SHADOW_TEX_W: usize = (PIN_SHADOW_SIDE_PX as usize) * 2 + SHADOW_TEX_CORE;
const SHADOW_TEX_H: usize =
    (PIN_SHADOW_TOP_PX as usize) + SHADOW_TEX_CORE + (PIN_SHADOW_BOTTOM_PX as usize);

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
// Plan B 画册与跨组迁移命令段
const CMD_PIN_GALLERY_PREV: usize = 3150;
const CMD_PIN_GALLERY_NEXT: usize = 3151;
const CMD_PIN_GALLERY_DETACH: usize = 3152;
const CMD_PIN_MOVE_GROUP_BASE: usize = 3200;
const CMD_PIN_MOVE_GROUP_MAX: usize = 3231;

/// 贴图窗口消息处理响应
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinResponse {
    None,
    Repaint,
    /// 方案 A 零闪动切换外围阴影轮廓（固定画布零 `SetWindowPos`/零 `ResizeBuffers` + 有序 `SetWindowRgn`）
    SyncBorder { show_border: bool },
    /// 销毁当前贴图 HWND（关闭暂存或彻底销毁均由代理在返回前完成状态分流）
    CloseWindow,
}

/// 贴图四分区右键菜单命令（纯 Safe 映射，支持 Plan B 画册翻页/独立钉出与跨组迁移）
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
    GalleryPrev,
    GalleryNext,
    GalleryDetach,
    MoveToGroup(usize),
    ClosePin,
    DestroyPin,
}

/// 贴图四分区右键菜单展示态与图片基本信息快照
#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub is_disk_backed: bool,
    pub group_name: String,
    pub is_default_group: bool,
    pub gallery_position: Option<(usize, usize)>,
    pub available_groups: Vec<(String, bool)>,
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
    shadow_bitmap: Option<&'a ID2D1Bitmap>,
    mosaic_bitmap: &'a mut Option<(u64, ID2D1Bitmap)>,
    text_formats: &'a mut TextFormatCache,
}

impl PinRenderContext<'_> {
    /// 绘制视口裁剪后的纯外围柔和阴影轮廓（零内边框、零毛玻璃）、1:1 平滑采样底图、无损矢量标注及可视区左上角自适应防溢出 HUD
    #[allow(clippy::too_many_arguments)]
    pub fn draw_frame(
        &mut self,
        logical_rect: PhysicalRect,
        viewport_rect: PhysicalRect,
        show_border: bool,
        _toolbar_visible: bool,
        hud_pill: Option<(&str, f32)>,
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

            // 2. 人因视觉科学预烘焙 9-Slice 纯外围柔光阴影（零中心 Overdraw、GPU 填充开销直降 >99%、0px 侵入图片内部）
            if show_border && !self.shadow_insets.is_zero() {
                if let Some(shadow_bmp) = self.shadow_bitmap {
                    draw_nine_slice_outer_shadow(self.rt, shadow_bmp, img_dst, self.shadow_insets);
                }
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
                        self.text_formats,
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
                        self.text_formats,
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

            // 5. 图片可视区左上角轻量 HUD（缩放百分比或 Plan B 画册进度；宽度严格钳位在视口内 + 硬件省略号裁剪，绝不溢出窗宽）
            if let Some((label, alpha)) = hud_pill {
                if !label.is_empty()
                    && alpha > 0.01
                    && self.viewport_w >= 40.0
                    && self.viewport_h >= 22.0
                {
                    let compact = self.viewport_w < 84.0 || self.viewport_h < 40.0;
                    let margin = if compact { 4.0 } else { 8.0 };
                    let avail_w = (self.viewport_w - margin * 2.0).max(24.0);
                    let font_dip = if compact { 10.0 } else { 11.5 };
                    let est_text_w: f32 = label
                        .chars()
                        .map(|c| {
                            if c.is_ascii() {
                                font_dip * 0.62
                            } else {
                                font_dip * 1.05
                            }
                        })
                        .sum();
                    let pad_x = if compact { 6.0 } else { 10.0 };
                    let min_w: f32 = if compact { 32.0 } else { 46.0 };
                    let max_w = avail_w.min(220.0);
                    let pill_w = (est_text_w + pad_x * 2.0).clamp(min_w.min(max_w), max_w);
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

                    let text_inset = if compact { 3.0 } else { 6.0 };
                    let text_rect = D2D_RECT_F {
                        left: (pill_rect.left + text_inset).min(pill_rect.right),
                        top: pill_rect.top,
                        right: (pill_rect.right - text_inset).max(pill_rect.left),
                        bottom: pill_rect.bottom,
                    };
                    let style = TextStyle {
                        size_dip: font_dip,
                        weight: FontWeight::SemiBold,
                        align: TextAlign::Center,
                        vcenter: true,
                        wrap: false,
                        color: ColorRgba::from_rgb_u8(245, 247, 250, alpha),
                    };
                    if let Some(fmt) = self.text_formats.get_or_create(self.dwrite, style) {
                        self.brush.SetColor(&style.color.to_d2d());
                        let utf16 = self.text_formats.encode_utf16(label);
                        self.rt.DrawText(
                            utf16,
                            &fmt,
                            &text_rect,
                            self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            Default::default(),
                        );
                    }
                }
            }
        }
    }
}

/// 圆角矩形解析符号距离场（SDF，内部为负、边界为 0、外部为正，用于亚像素无阶梯抗锯齿烘焙）
#[inline]
fn rounded_rect_sdf(px: f32, py: f32, l: f32, t: f32, r: f32, b: f32, radius: f32) -> f32 {
    let cx = (l + r) * 0.5;
    let cy = (t + b) * 0.5;
    let half_w = ((r - l) * 0.5).max(0.0);
    let half_h = ((b - t) * 0.5).max(0.0);
    let rad = radius.min(half_w).min(half_h);
    let qx = (px - cx).abs() - (half_w - rad);
    let qy = (py - cy).abs() - (half_h - rad);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
}

/// 一次性在 CPU 烘焙 60×60（仅 14.4 KB）预乘 Alpha 9-Slice 人因双层外围柔光阴影纹理
///
/// @description 精确复现「9 层环境柔光扩散影 + 3 层紧贴边缘接触影」视觉层次，并通过解析 SDF 亚像素抗锯齿消除马赫带；
///              中心 32×32 图片占位区严格写入全透明 `[0, 0, 0, 0]`，配合 9-Slice 仅绘制 4 条外围窄边与 4 个小角，
///              彻底消灭原 12× 全屏实心圆角 Overdraw（1080p 单帧阴影像素填充从 2,590 万降至 8.8 万，降低 99.6%+）
/// @author Ahxin
/// @date 2026-12-30
fn bake_perceptual_shadow_9slice_bgra() -> Vec<u8> {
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
    const CONTACT_SHELLS: [(f32, f32, f32); 3] = [
        (2.4, 0.5, 0.052),
        (1.5, 0.35, 0.075),
        (0.85, 0.2, 0.115),
    ];

    let img_l = PIN_SHADOW_SIDE_PX as f32;
    let img_t = PIN_SHADOW_TOP_PX as f32;
    let img_r = img_l + SHADOW_TEX_CORE as f32;
    let img_b = img_t + SHADOW_TEX_CORE as f32;

    let mut buf = vec![0u8; SHADOW_TEX_W * SHADOW_TEX_H * 4];
    for py in 0..SHADOW_TEX_H {
        let y = py as f32 + 0.5;
        for px in 0..SHADOW_TEX_W {
            let x = px as f32 + 0.5;
            // 中心虚拟图片区保持 100% 透明，严禁侵入图片内部 1 像素
            if x >= img_l && x <= img_r && y >= img_t && y <= img_b {
                continue;
            }

            let mut acc_alpha = 0.0f32;
            for (spread, alpha) in AMBIENT_SHELLS {
                let top_exp = (spread - 1.8).max(0.5);
                let sdf = rounded_rect_sdf(
                    x,
                    y,
                    img_l - spread,
                    img_t - top_exp,
                    img_r + spread,
                    img_b + spread + 1.8,
                    spread * 0.78,
                );
                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let la = alpha * cov;
                    acc_alpha = la + acc_alpha * (1.0 - la);
                }
            }
            for (spread, dy, alpha) in CONTACT_SHELLS {
                let top_exp = (spread - dy * 0.5).max(0.4);
                let sdf = rounded_rect_sdf(
                    x,
                    y,
                    img_l - spread,
                    img_t - top_exp,
                    img_r + spread,
                    img_b + spread + dy,
                    spread + 0.5,
                );
                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let la = alpha * cov;
                    acc_alpha = la + acc_alpha * (1.0 - la);
                }
            }

            let a_u8 = (acc_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            if a_u8 == 0 {
                continue;
            }
            // 冷墨色基底 rgb(8, 12, 20) 转预乘 Alpha BGRA
            let a_norm = f32::from(a_u8) / 255.0;
            let b = (20.0 * a_norm).round().clamp(0.0, f32::from(a_u8)) as u8;
            let g = (12.0 * a_norm).round().clamp(0.0, f32::from(a_u8)) as u8;
            let r = (8.0 * a_norm).round().clamp(0.0, f32::from(a_u8)) as u8;
            let off = (py * SHADOW_TEX_W + px) * 4;
            buf[off] = b;
            buf[off + 1] = g;
            buf[off + 2] = r;
            buf[off + 3] = a_u8;
        }
    }
    buf
}

/// 仅对图片真实外露的四边窄带与对应外角执行 9-Slice GPU 纹理贴片绘制（零中心 Overdraw、离屏裁切边无缝平直收口）
unsafe fn draw_nine_slice_outer_shadow(
    rt: &ID2D1RenderTarget,
    shadow_bmp: &ID2D1Bitmap,
    img: D2D_RECT_F,
    insets: PinShadowInsets,
) {
    let w = (img.right - img.left).max(0.0);
    let h = (img.bottom - img.top).max(0.0);
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    let sl = PIN_SHADOW_SIDE_PX as f32;
    let st = PIN_SHADOW_TOP_PX as f32;
    let sr = PIN_SHADOW_SIDE_PX as f32;
    let sb = PIN_SHADOW_BOTTOM_PX as f32;
    let core = SHADOW_TEX_CORE as f32;
    let tw = SHADOW_TEX_W as f32;
    let th = SHADOW_TEX_H as f32;

    let cx = SHADOW_CORNER_INSET.min(w * 0.5);
    let cy = SHADOW_CORNER_INSET.min(h * 0.5);

    let has_l = insets.left > 0;
    let has_t = insets.top > 0;
    let has_r = insets.right > 0;
    let has_b = insets.bottom > 0;

    let il = insets.left as f32;
    let it = insets.top as f32;
    let ir = insets.right as f32;
    let ib = insets.bottom as f32;

    let blit = |src: D2D_RECT_F, dst: D2D_RECT_F| {
        if dst.right > dst.left && dst.bottom > dst.top && src.right > src.left && src.bottom > src.top
        {
            // SAFETY: 处于 BeginDraw / EndDraw 之间，使用线性过滤贴绘预烘焙 9-Slice 阴影切片
            unsafe {
                rt.DrawBitmap(
                    shadow_bmp,
                    Some(&dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    Some(&src),
                );
            }
        }
    };

    // 1. 四条纯外围直边带（采样纹理正中 2px 平直不变段拉伸，若相邻边被裁切则直边平直延伸至裁切端点）
    let mid_x0 = sl + 15.0;
    let mid_x1 = sl + 17.0;
    let mid_y0 = st + 15.0;
    let mid_y1 = st + 17.0;

    if has_t {
        let dl = if has_l { img.left + cx } else { img.left };
        let dr = if has_r { img.right - cx } else { img.right };
        blit(
            D2D_RECT_F { left: mid_x0, top: 0.0, right: mid_x1, bottom: st },
            D2D_RECT_F { left: dl, top: img.top - it, right: dr, bottom: img.top },
        );
    }
    if has_b {
        let dl = if has_l { img.left + cx } else { img.left };
        let dr = if has_r { img.right - cx } else { img.right };
        blit(
            D2D_RECT_F { left: mid_x0, top: st + core, right: mid_x1, bottom: st + core + sb },
            D2D_RECT_F { left: dl, top: img.bottom, right: dr, bottom: img.bottom + ib },
        );
    }
    if has_l {
        let dt = if has_t { img.top + cy } else { img.top };
        let db = if has_b { img.bottom - cy } else { img.bottom };
        blit(
            D2D_RECT_F { left: 0.0, top: mid_y0, right: sl, bottom: mid_y1 },
            D2D_RECT_F { left: img.left - il, top: dt, right: img.left, bottom: db },
        );
    }
    if has_r {
        let dt = if has_t { img.top + cy } else { img.top };
        let db = if has_b { img.bottom - cy } else { img.bottom };
        blit(
            D2D_RECT_F { left: sl + core, top: mid_y0, right: sl + core + sr, bottom: mid_y1 },
            D2D_RECT_F { left: img.right, top: dt, right: img.right + ir, bottom: db },
        );
    }

    // 2. 四个柔和外角（仅当相邻两边均未裁切外露时绘制，单角仅 28×26 像素且内角在纹理中已全透明）
    if has_l && has_t {
        blit(
            D2D_RECT_F { left: 0.0, top: 0.0, right: sl + cx, bottom: st + cy },
            D2D_RECT_F {
                left: img.left - il,
                top: img.top - it,
                right: img.left + cx,
                bottom: img.top + cy,
            },
        );
    }
    if has_r && has_t {
        blit(
            D2D_RECT_F { left: sl + core - cx, top: 0.0, right: tw, bottom: st + cy },
            D2D_RECT_F {
                left: img.right - cx,
                top: img.top - it,
                right: img.right + ir,
                bottom: img.top + cy,
            },
        );
    }
    if has_l && has_b {
        blit(
            D2D_RECT_F { left: 0.0, top: st + core - cy, right: sl + cx, bottom: th },
            D2D_RECT_F {
                left: img.left - il,
                top: img.bottom - cy,
                right: img.left + cx,
                bottom: img.bottom + ib,
            },
        );
    }
    if has_r && has_b {
        blit(
            D2D_RECT_F { left: sl + core - cx, top: st + core - cy, right: tw, bottom: th },
            D2D_RECT_F {
                left: img.right - cx,
                top: img.bottom - cy,
                right: img.right + ir,
                bottom: img.bottom + ib,
            },
        );
    }
}

/// 查询当前主显示器的实时垂直刷新率（Hz），用于计算拖拽位移节拍上限（半个 VSync 周期）
pub(crate) fn query_current_display_refresh_hz() -> u32 {
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: 读取当前显示模式刷新率（只读无副作用，耗时 < 0.05 ms）
    let ok = unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool() };
    if ok && (30..=500).contains(&dm.dmDisplayFrequency) {
        dm.dmDisplayFrequency
    } else {
        60
    }
}

/// 根据显示器刷新率计算奈奎斯特半帧拖拽节拍（微秒）：既保证 60/120/144/240Hz 满帧丝滑，又杜绝 1000Hz+ 鼠标轰炸 DWM
#[inline]
fn drag_min_interval_us_for_hz(hz: u32) -> u64 {
    let clamped = u64::from(hz.clamp(60, 240));
    (1_000_000 / (clamped * 2)).clamp(2_000, 8_000)
}

/// 根据当前显示器刷新率返回建议的高刷按键移动帧间隔（毫秒：≥120Hz 用 8ms，其余用 16ms）
#[inline]
pub(crate) fn key_move_frame_ms_for_hz(hz: u32) -> u32 {
    if hz >= 120 {
        8
    } else {
        16
    }
}

/// 同步读取四个方向键的实时物理按下掩码（用于定时器回调自愈防卡键）
pub(crate) fn read_live_arrow_key_mask() -> u8 {
    // SAFETY: GetKeyState 为当前线程消息队列只读按键状态查询，无副作用
    unsafe {
        let down = |vk: u16| -> bool { (GetKeyState(i32::from(vk)) as u16 & 0x8000) != 0 };
        let mut mask = 0u8;
        if down(VK_LEFT.0) {
            mask |= PIN_DIR_LEFT;
        }
        if down(VK_RIGHT.0) {
            mask |= PIN_DIR_RIGHT;
        }
        if down(VK_UP.0) {
            mask |= PIN_DIR_UP;
        }
        if down(VK_DOWN.0) {
            mask |= PIN_DIR_DOWN;
        }
        mask
    }
}

/// 按方案 A 更新窗口裁剪区：关闭轮廓时将窗口裁剪至精确图片视口区，使外围 14px 透明留白 100% 跨进程穿透点击；
/// 开启轮廓时解除裁剪区恢复完整外围柔光阴影。成功提交 `HRGN` 后由系统接管所有权，失败时立即 `DeleteObject` 防泄露。
fn apply_border_window_rgn(
    hwnd: HWND,
    show_border: bool,
    insets: PinShadowInsets,
    viewport_size: (u32, u32),
) {
    // SAFETY: 主 UI 线程维护当前存活贴图窗口的区域裁剪；SetWindowRgn 失败时严格回收临时 HRGN
    unsafe {
        if show_border || insets.is_zero() {
            let _ = SetWindowRgn(hwnd, None, false);
            return;
        }
        let left = insets.left;
        let top = insets.top;
        let right = left.saturating_add(viewport_size.0.max(1) as i32);
        let bottom = top.saturating_add(viewport_size.1.max(1) as i32);
        let hrgn = CreateRectRgn(left, top, right, bottom);
        if hrgn.is_invalid() || hrgn.0.is_null() {
            return;
        }
        if SetWindowRgn(hwnd, Some(hrgn), false) == 0 {
            let _ = DeleteObject(hrgn.into());
        }
    }
}

#[derive(Clone, Copy)]
struct PendingDragMove {
    hwnd_x: i32,
    hwnd_y: i32,
    toolbar: Option<(isize, i32, i32)>,
}

/// 使用 `SWP_NOSENDCHANGING`（并在带工具栏时通过 `DeferWindowPos` 单帧原子批处理）移动窗口，最小化 DWM 重排开销
unsafe fn commit_batched_window_move(hwnd: HWND, mv: PendingDragMove) {
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING;
    if let Some((tb_raw, tb_x, tb_y)) = mv.toolbar {
        // SAFETY: 原子批提交贴图与同尺寸浮动工具栏位置，单次通知 DWM 避免两窗错位撕裂
        if let Ok(hdwp) = unsafe { BeginDeferWindowPos(2) } {
            let tb_hwnd = HWND(tb_raw as *mut c_void);
            if let Ok(hdwp) =
                unsafe { DeferWindowPos(hdwp, hwnd, None, mv.hwnd_x, mv.hwnd_y, 0, 0, flags) }
            {
                if let Ok(hdwp) =
                    unsafe { DeferWindowPos(hdwp, tb_hwnd, None, tb_x, tb_y, 0, 0, flags) }
                {
                    let _ = unsafe { EndDeferWindowPos(hdwp) };
                    return;
                }
            }
        }
        // SAFETY: DeferWindowPos 异常兜底逐个移动
        unsafe {
            let _ = SetWindowPos(hwnd, None, mv.hwnd_x, mv.hwnd_y, 0, 0, flags);
            let _ = SetWindowPos(HWND(tb_raw as *mut c_void), None, tb_x, tb_y, 0, 0, flags);
        }
    } else {
        // SAFETY: 单窗高频纯位移（带 SWP_NOSENDCHANGING 省去同步 WM_WINDOWPOSCHANGING 往返）
        unsafe {
            let _ = SetWindowPos(hwnd, None, mv.hwnd_x, mv.hwnd_y, 0, 0, flags);
        }
    }
}

/// 贴图窗口业务代理接口（完全 Safe，由 `ergonkit-features::screenshot::pin_session` 实现）
pub trait PinWindowDelegate {
    /// 只读访问原始底图供宿主创建初始/设备重建后的 Direct2D 位图（零克隆）
    fn with_base_image(&self, f: &mut dyn FnMut(&BgraImage));
    /// 返回 `(图片可视视口矩形, 固定外围画布留白边距, 初始不透明度 20..=100, 初始是否显示外围轮廓阴影)`
    fn initial_geometry(&self) -> (PhysicalRect, PinShadowInsets, u8, bool);
    fn on_attached(&mut self, handle: PinWindowHandle);
    fn on_paint(&mut self, ctx: &mut PinRenderContext<'_>);
    fn on_timer(&mut self) -> PinResponse;
    /// 方向键长按加速步进定时器回调（传入系统实时方向键物理掩码以自愈防卡键）
    fn on_key_move_timer(&mut self, _live_arrow_mask: u8) -> PinResponse {
        PinResponse::None
    }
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
    fn on_mouse_wheel(&mut self, steps: i32, ctrl_down: bool, alt_down: bool) -> PinResponse;
    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers, is_repeat: bool) -> PinResponse;
    fn on_key_up(&mut self, _vk: u32, _mods: KeyModifiers) -> PinResponse {
        PinResponse::None
    }
    fn on_focus_lost(&mut self) -> PinResponse {
        PinResponse::None
    }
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

    /// Plan B 单窗画册核心：原地复用当前 HWND、GPU 设备、阴影纹理与 DComp 视觉树，
    /// 仅替换底图 `ID2D1Bitmap` 并按需调整 SwapChain 尺寸，旧纹理立刻丢弃冲洗，实现严格 O(1) 内存秒切画册图
    pub fn replace_image_and_geometry_atomic(
        self,
        image: &BgraImage,
        viewport: PhysicalRect,
        shadow_insets: PinShadowInsets,
    ) -> ErgonResult<()> {
        let vp_w = viewport.width().max(1) as u32;
        let vp_h = viewport.height().max(1) as u32;
        let hwnd_rect = shadow_insets.expand_rect(viewport);
        let sw_w = hwnd_rect.width().max(1) as u32;
        let sw_h = hwnd_rect.height().max(1) as u32;

        // SAFETY: 主 UI 线程持有唯一 PinWindowInner 借用；先释放旧底图与马赛克纹理再上传新纹理，避免双份大纹理重叠峰值
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PinWindowInner;
            if ptr.is_null() {
                return Err(ErgonError::Graphics(String::from("贴图窗口已销毁")));
            }
            let inner = &*ptr;
            let show_border = {
                let mut r = inner.render.borrow_mut();
                r.mosaic_bitmap = None;
                r.base_bitmap = None;
                // 先冲洗释放旧底图显存再分配新纹理，避免画册切图瞬间新旧大纹理显存叠加
                if let Some(lease) = r.dcomp_lease.as_ref() {
                    lease.flush_after_surface_release();
                }

                let ctx = r
                    .d2d_ctx
                    .as_ref()
                    .ok_or_else(|| ErgonError::Graphics(String::from("贴图 D2D 上下文缺失")))?;
                let bmp_props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                let rt_ref: &ID2D1RenderTarget = ctx;
                let next_bmp = rt_ref
                    .CreateBitmap(
                        D2D_SIZE_U {
                            width: image.width,
                            height: image.height,
                        },
                        Some(image.pixels.as_ptr().cast::<c_void>()),
                        image.stride(),
                        &bmp_props,
                    )
                    .map_err(|e| ErgonError::Graphics(format!("画册原地替换底图失败: {e}")))?;

                r.base_bitmap = Some(next_bmp);
                r.base_size = (image.width, image.height);
                r.viewport_size = (vp_w, vp_h);
                r.shadow_insets = shadow_insets;
                r.last_hwnd_pos = Some((hwnd_rect.left, hwnd_rect.top));
                r.pending_drag_move = None;
                if r.swap_size != (sw_w, sw_h) {
                    let _ = r.resize_swap_chain(sw_w, sw_h);
                }
                r.needs_present = true;
                r.show_border
            };

            let _ = SetWindowPos(
                self.hwnd,
                None,
                hwnd_rect.left,
                hwnd_rect.top,
                sw_w as i32,
                sw_h as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
            );
            if !show_border {
                apply_border_window_rgn(self.hwnd, false, shadow_insets, (vp_w, vp_h));
            }
            if inner.delegate.try_borrow_mut().is_ok() {
                render_and_present(self.hwnd, inner);
            }
        }
        Ok(())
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
            let (drag_mode, show_border) = {
                let mut r = inner.render.borrow_mut();
                r.viewport_size = (vp_w, vp_h);
                r.shadow_insets = shadow_insets;
                r.last_hwnd_pos = Some((hwnd_rect.left, hwnd_rect.top));
                r.pending_drag_move = None;
                if r.swap_size != (sw_w, sw_h) {
                    let _ = r.resize_swap_chain(sw_w, sw_h);
                }
                r.needs_present = true;
                (r.drag_mode_active, r.show_border)
            };
            let _ = SetWindowPos(
                self.hwnd,
                None,
                hwnd_rect.left,
                hwnd_rect.top,
                sw_w as i32,
                sw_h as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
            );
            // 关闭轮廓状态下视口缩放/变更时同步刷新裁剪区，确保缩放后的新区域不被旧 Region 裁切且外围透明区保持穿透
            if !show_border {
                apply_border_window_rgn(self.hwnd, false, shadow_insets, (vp_w, vp_h));
            }
            // 拖拽超屏大图边缘时交由 WM_PAINT 合并提交防止 1000Hz Present(0) 阻塞；缩放则同帧立即渲染
            if drag_mode {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            } else if inner.delegate.try_borrow_mut().is_ok() {
                render_and_present(self.hwnd, inner);
            }
        }
    }

    /// 切换窗口高速拖拽模式：起手同步显示器刷新率计算半帧节拍，松手立即补齐挂起的末像素落点
    pub fn set_drag_mode(self, active: bool) {
        // SAFETY: 主 UI 线程管理拖拽节拍与补帧定时器
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PinWindowInner;
            if ptr.is_null() {
                return;
            }
            let inner = &*ptr;
            let flush_move = {
                let mut r = inner.render.borrow_mut();
                r.drag_mode_active = active;
                if active {
                    let hz = query_current_display_refresh_hz();
                    r.drag_min_interval_us = drag_min_interval_us_for_hz(hz);
                    r.last_drag_move_qpc = 0;
                    r.pending_drag_move = None;
                    None
                } else {
                    r.pending_drag_move.take()
                }
            };
            if !active {
                let _ = KillTimer(Some(self.hwnd), PIN_DRAG_FLUSH_TIMER_ID);
                if let Some(mv) = flush_move {
                    commit_batched_window_move(self.hwnd, mv);
                    inner.render.borrow_mut().last_hwnd_pos = Some((mv.hwnd_x, mv.hwnd_y));
                }
            }
        }
    }

    /// 节拍化原子移动贴图（及可选同尺寸浮动工具栏）：零 GPU 重绘、队列去重、半 VSync 节拍防 1000Hz 鼠标卡死 DWM
    pub fn set_position_batched(
        self,
        viewport_origin: PhysicalPoint,
        shadow_insets: PinShadowInsets,
        toolbar_move: Option<(isize, PhysicalPoint)>,
    ) {
        let hwnd_x = viewport_origin.x - shadow_insets.left;
        let hwnd_y = viewport_origin.y - shadow_insets.top;
        let mv = PendingDragMove {
            hwnd_x,
            hwnd_y,
            toolbar: toolbar_move.map(|(h, pt)| (h, pt.x, pt.y)),
        };

        // SAFETY: 在主 UI 线程按显示器刷新率半帧节拍提交 DeferWindowPos/SetWindowPos，未到节拍时挂起并由 8ms 补帧定时器兜底
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *const PinWindowInner;
            if ptr.is_null() {
                commit_batched_window_move(self.hwnd, mv);
                return;
            }
            let inner = &*ptr;
            let should_commit_now = {
                let mut r = inner.render.borrow_mut();
                if r.last_hwnd_pos == Some((hwnd_x, hwnd_y))
                    && r.pending_drag_move.is_none()
                    && mv.toolbar.is_none()
                {
                    return;
                }
                if r.drag_mode_active {
                    let now_qpc = r.drag_clock.qpc_now();
                    let elapsed_us = if r.last_drag_move_qpc == 0 {
                        u64::MAX
                    } else {
                        r.drag_clock.elapsed_us(r.last_drag_move_qpc, now_qpc)
                    };
                    if elapsed_us >= r.drag_min_interval_us {
                        r.last_drag_move_qpc = now_qpc;
                        r.last_hwnd_pos = Some((hwnd_x, hwnd_y));
                        r.pending_drag_move = None;
                        true
                    } else {
                        r.pending_drag_move = Some(mv);
                        false
                    }
                } else {
                    r.last_hwnd_pos = Some((hwnd_x, hwnd_y));
                    r.pending_drag_move = None;
                    true
                }
            };

            if should_commit_now {
                let _ = KillTimer(Some(self.hwnd), PIN_DRAG_FLUSH_TIMER_ID);
                commit_batched_window_move(self.hwnd, mv);
            } else {
                let _ = SetTimer(Some(self.hwnd), PIN_DRAG_FLUSH_TIMER_ID, 8, None);
            }
        }
    }

    /// 仅移动贴图窗口位置（屏内与全屏高频拖拽零尺寸/阴影变更路径，零 GPU 重绘）
    pub fn set_position(self, viewport_origin: PhysicalPoint, shadow_insets: PinShadowInsets) {
        self.set_position_batched(viewport_origin, shadow_insets, None);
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
            if let (Some(effect), Some(lease)) = (r.dcomp_effect.as_ref(), r.dcomp_lease.as_ref()) {
                let _ = effect.SetOpacity2(opacity);
                let _ = lease.dcomp_device().Commit();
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

    /// 按需启停方向键长按平滑加速定时器（死区期仅 1 次唤醒，松键/失焦立即 KillTimer 归零 CPU）
    pub fn set_key_move_timer(self, interval_ms: Option<u32>) {
        // SAFETY: 定时器绑定至当前存活贴图窗口，WM_DESTROY 自动清理
        unsafe {
            match interval_ms {
                Some(ms) => {
                    let _ = SetTimer(Some(self.hwnd), PIN_KEY_MOVE_TIMER_ID, ms.max(4), None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), PIN_KEY_MOVE_TIMER_ID);
                }
            }
        }
    }

    /// 读取当前显示器刷新率对应的建议高刷步进帧间隔（60Hz → 16ms，≥120Hz → 8ms）
    pub fn recommended_key_move_frame_ms(self) -> u32 {
        key_move_frame_ms_for_hz(query_current_display_refresh_hz())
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
    show_border: bool,
    swap_size: (u32, u32),
    opacity_f32: f32,
    needs_present: bool,
    swap_chain: Option<IDXGISwapChain1>,
    d2d_ctx: Option<ID2D1DeviceContext>,
    target_bmp: Option<ID2D1Bitmap1>,
    brush: Option<ID2D1SolidColorBrush>,
    base_bitmap: Option<ID2D1Bitmap>,
    shadow_bitmap: Option<ID2D1Bitmap>,
    mosaic_bitmap: Option<(u64, ID2D1Bitmap)>,
    dcomp_target: Option<IDCompositionTarget>,
    dcomp_visual: Option<IDCompositionVisual>,
    dcomp_effect: Option<IDCompositionEffectGroup>,
    dcomp_lease: Option<SharedDCompLease>,
    text_formats: TextFormatCache,
    current_cursor: OverlayCursor,
    middle_down_inside: bool,
    drag_mode_active: bool,
    drag_clock: SystemClock,
    drag_min_interval_us: u64,
    last_drag_move_qpc: i64,
    last_hwnd_pos: Option<(i32, i32)>,
    pending_drag_move: Option<PendingDragMove>,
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

        if self.dcomp_lease.is_none() {
            self.dcomp_lease = Some(SharedDCompLease::acquire()?);
        }

        let Some(lease) = self.dcomp_lease.as_ref() else {
            return Err(ErgonError::Graphics(String::from("Pin GPU 后端缺失")));
        };
        let dxgi_device = lease.dxgi_device();
        let dxgi_factory = lease.dxgi_factory();
        let d2d_device = lease.d2d_device();
        let dcomp_device = lease.dcomp_device();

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

            let target_bmp =
                bind_swap_chain_target(&swap_chain, &d2d_ctx, D2D1_ALPHA_MODE_PREMULTIPLIED)?;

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

            // 一次性烘焙 60×60 9-Slice 预乘 Alpha 外围阴影贴图（14.4 KB），彻底消除 12× 全屏 Overdraw
            let shadow_pixels = bake_perceptual_shadow_9slice_bgra();
            let shadow_props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let shadow_bitmap = rt_ref
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: SHADOW_TEX_W as u32,
                        height: SHADOW_TEX_H as u32,
                    },
                    Some(shadow_pixels.as_ptr().cast::<c_void>()),
                    (SHADOW_TEX_W * 4) as u32,
                    &shadow_props,
                )
                .ok();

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
            self.shadow_bitmap = shadow_bitmap;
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
            let next_target = bind_swap_chain_target(sc, ctx, D2D1_ALPHA_MODE_PREMULTIPLIED)?;
            self.target_bmp = Some(next_target);
            self.swap_size = (w, h);
        }
        Ok(())
    }

    fn release_gpu_resources(&mut self, invalidate_backend: bool) {
        // SAFETY: 销毁前先解绑 D2D 渲染目标及 DirectComposition 视觉树，确保 SwapChain 跨进程与驱动引用立即归零
        unsafe {
            if let Some(ctx) = self.d2d_ctx.as_ref() {
                ctx.SetTarget(None);
            }
            if let Some(vis) = self.dcomp_visual.as_ref() {
                let _ = vis.SetContent(None);
                let _ = vis.SetEffect(None);
            }
            if let Some(tgt) = self.dcomp_target.as_ref() {
                let _ = tgt.SetRoot(None);
            }
        }
        self.mosaic_bitmap = None;
        self.shadow_bitmap = None;
        self.base_bitmap = None;
        self.brush = None;
        self.target_bmp = None;
        self.d2d_ctx = None;
        self.dcomp_effect = None;
        self.dcomp_visual = None;
        self.dcomp_target = None;
        self.swap_chain = None;
        if let Some(lease) = self.dcomp_lease.take() {
            if invalidate_backend {
                lease.invalidate_and_release();
            } else {
                // 通知 DWM 立刻提交解绑并冲洗 D3D11 延迟销毁队列，随后 Drop 租约（归零时按严格逆序彻底释设备并 Trim）
                lease.flush_after_surface_release();
                drop(lease);
            }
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
    window_lease: RefCell<Option<crate::diagnostics::VisibleWindowLease>>,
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
            dcomp_lease,
            d2d_ctx,
            brush,
            base_bitmap,
            shadow_bitmap,
            mosaic_bitmap,
            text_formats,
            swap_chain,
            ..
        } = &mut *r;

        if let (Some(lease), Some(ctx), Some(br), Some(base_bmp), Some(sc)) = (
            dcomp_lease.as_ref(),
            d2d_ctx.as_ref(),
            brush.as_ref(),
            base_bitmap.as_ref(),
            swap_chain.as_ref(),
        ) {
            let factory_base: &ID2D1Factory = lease.d2d_factory();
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
                        dwrite: lease.dwrite(),
                        rt: rt_base,
                        brush: br,
                        base_bitmap: base_bmp,
                        shadow_bitmap: shadow_bitmap.as_ref(),
                        mosaic_bitmap,
                        text_formats,
                    };
                    delegate.on_paint(&mut rctx);
                }
                if ctx.EndDraw(None, None).is_err()
                    || sc.Present(0, Default::default()).is_err()
                    || lease.dcomp_device().Commit().is_err()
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
        r.release_gpu_resources(true);
        if r.init_render_resources(hwnd, sw_w, sw_h, &**delegate).is_ok() {
            // SAFETY: 请求重新绘制恢复画面
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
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

    let (viewport, shadow_insets, initial_opacity, initial_show_border) =
        delegate.initial_geometry();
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
            show_border: initial_show_border,
            swap_size: (sw_w, sw_h),
            opacity_f32: (f32::from(initial_opacity.clamp(20, 100))) / 100.0,
            needs_present: false,
            swap_chain: None,
            d2d_ctx: None,
            target_bmp: None,
            brush: None,
            base_bitmap: None,
            shadow_bitmap: None,
            mosaic_bitmap: None,
            dcomp_target: None,
            dcomp_visual: None,
            dcomp_effect: None,
            dcomp_lease: None,
            text_formats: TextFormatCache::new(),
            current_cursor: OverlayCursor::Arrow,
            middle_down_inside: false,
            drag_mode_active: false,
            drag_clock: SystemClock::new(),
            drag_min_interval_us: drag_min_interval_us_for_hz(query_current_display_refresh_hz()),
            last_drag_move_qpc: 0,
            last_hwnd_pos: Some((hwnd_rect.left, hwnd_rect.top)),
            pending_drag_move: None,
        }),
        delegate: RefCell::new(delegate),
        locale,
        window_lease: RefCell::new(Some(crate::diagnostics::VisibleWindowLease::acquire())),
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
        // 若初始/恢复态已关闭轮廓，立刻裁剪窗口至精确图片区，确保外围 14px 透明区 100% 跨进程点击穿透
        if !initial_show_border {
            apply_border_window_rgn(hwnd, false, shadow_insets, (vp_w, vp_h));
        }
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
        // SAFETY: 停止定时器、解绑指针、彻底冲洗释放 GPU 资源与业务快照并归还窗口租约；
        // 当最后一张贴图销毁且共享 GPU 归零时压缩堆并扫除驱动/WIC 死冷页（若有打开的设置窗则自动保活 ~10 MB 热页）
        unsafe {
            let _ = KillTimer(Some(hwnd), PIN_HUD_TIMER_ID);
            let _ = KillTimer(Some(hwnd), PIN_DRAG_FLUSH_TIMER_ID);
            let _ = KillTimer(Some(hwnd), PIN_KEY_MOVE_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr);
            boxed.render.borrow_mut().release_gpu_resources(false);
            boxed.delegate.borrow_mut().on_destroyed();
            *boxed.window_lease.borrow_mut() = None;
            drop(boxed);
            let _ = crate::diagnostics::trim_after_heavy_session(shared_dcomp_active_refs() == 0);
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
        WM_TIMER if wparam.0 == PIN_KEY_MOVE_TIMER_ID => {
            let live_mask = read_live_arrow_key_mask();
            let resp = inner.delegate.borrow_mut().on_key_move_timer(live_mask);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PIN_DRAG_FLUSH_TIMER_ID => {
            // SAFETY: 停手补帧定时器触发后立刻关闭并将挂起的末像素位置精准提交
            unsafe {
                let _ = KillTimer(Some(hwnd), PIN_DRAG_FLUSH_TIMER_ID);
            }
            let pending = {
                let mut r = inner.render.borrow_mut();
                if let Some(mv) = r.pending_drag_move.take() {
                    r.last_drag_move_qpc = r.drag_clock.qpc_now();
                    r.last_hwnd_pos = Some((mv.hwnd_x, mv.hwnd_y));
                    Some(mv)
                } else {
                    None
                }
            };
            if let Some(mv) = pending {
                // SAFETY: 主 UI 线程原子提交最后一次拖拽位移
                unsafe {
                    commit_batched_window_move(hwnd, mv);
                }
            }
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
            let mut latest_lparam = lparam;
            if inner.render.borrow().drag_mode_active {
                // 拖拽窗口态吞并队列中积压的陈旧 WM_MOUSEMOVE（高回报率 1000Hz+ 鼠标零排队滞后），不影响自由绘线采样
                let mut next_msg = MSG::default();
                // SAFETY: 仅合并属于当前贴图窗口的排队 WM_MOUSEMOVE
                unsafe {
                    while PeekMessageW(
                        &mut next_msg,
                        Some(hwnd),
                        WM_MOUSEMOVE,
                        WM_MOUSEMOVE,
                        PM_REMOVE,
                    )
                    .as_bool()
                    {
                        latest_lparam = next_msg.lParam;
                    }
                }
            }
            let mut screen = POINT::default();
            // SAFETY: 读取屏幕物理坐标供窗口无漂移拖拽
            unsafe {
                let _ = GetCursorPos(&mut screen);
            }
            let raw_client = lparam_to_client(latest_lparam);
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
            // SAFETY: 检测 Ctrl / Alt 状态（Ctrl+滚轮调透明度，Alt+滚轮画册翻页，普通滚轮左上角锚点丝滑缩放）
            let ctrl_down = unsafe { (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0 };
            let alt_down = unsafe { (GetKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0 };
            let resp = inner
                .delegate
                .borrow_mut()
                .on_mouse_wheel(step_val, ctrl_down, alt_down);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let is_repeat = ((lparam.0 as usize) & (1usize << 30)) != 0;
            let mods = read_current_key_modifiers();
            let resp = inner.delegate.borrow_mut().on_key_down(vk, mods, is_repeat);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_KEYUP => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let mods = read_current_key_modifiers();
            let resp = inner.delegate.borrow_mut().on_key_up(vk, mods);
            apply_pin_response(hwnd, inner, resp);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let resp = inner.delegate.borrow_mut().on_focus_lost();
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
        PinResponse::SyncBorder { show_border } => {
            let (insets, vp_size) = {
                let mut r = inner.render.borrow_mut();
                r.show_border = show_border;
                (r.shadow_insets, r.viewport_size)
            };
            if show_border {
                // 开启轮廓：先解除窗口裁剪区（此时外围仍全透明，视觉 0 变化），再单帧 GPU 绘制柔光阴影并 Commit
                apply_border_window_rgn(hwnd, true, insets, vp_size);
                render_and_present(hwnd, inner);
            } else {
                // 关闭轮廓：先单帧清空阴影并 Commit（图片 0 位移），再裁剪窗口至精确图片区使外围 14px 透明区透传点击
                render_and_present(hwnd, inner);
                apply_border_window_rgn(hwnd, false, insets, vp_size);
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
        CMD_PIN_GALLERY_PREV => Some(PinMenuCommand::GalleryPrev),
        CMD_PIN_GALLERY_NEXT => Some(PinMenuCommand::GalleryNext),
        CMD_PIN_GALLERY_DETACH => Some(PinMenuCommand::GalleryDetach),
        CMD_PIN_MOVE_GROUP_BASE..=CMD_PIN_MOVE_GROUP_MAX => {
            Some(PinMenuCommand::MoveToGroup(raw - CMD_PIN_MOVE_GROUP_BASE))
        }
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

    // === Plan B 画册与分组子区 ===
    if let Some((cur, total)) = state.gallery_position {
        let nav_flag = if total > 1 {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        append_item(
            &menu,
            nav_flag,
            CMD_PIN_GALLERY_PREV,
            loc.get(TextKey::PinGalleryPrev),
        );
        append_item(
            &menu,
            nav_flag,
            CMD_PIN_GALLERY_NEXT,
            loc.get(TextKey::PinGalleryNext),
        );
        append_item(
            &menu,
            MF_STRING,
            CMD_PIN_GALLERY_DETACH,
            &format!("{} ({cur}/{total})", loc.get(TextKey::PinGalleryDetach)),
        );
    }

    if !state.available_groups.is_empty() {
        if let Some(group_sub) = create_popup_owned() {
            for (idx, (gname, is_current)) in state.available_groups.iter().take(32).enumerate() {
                let flag = MF_STRING
                    | if *is_current {
                        MF_CHECKED | MF_GRAYED
                    } else {
                        MF_UNCHECKED
                    };
                append_item(&group_sub, flag, CMD_PIN_MOVE_GROUP_BASE + idx, gname);
            }
            let group_title = loc.fmt1(TextKey::PinMoveToGroup, &state.group_name);
            append_submenu(&menu, group_sub, &group_title);
        }
    }

    append_sep(&menu);

    // === 区域 3：关闭 / 销毁（或从分组删除） ===
    append_item(&menu, MF_STRING, CMD_PIN_CLOSE, loc.get(TextKey::PinClose));
    let destroy_label = if state.is_default_group {
        loc.get(TextKey::PinDestroy)
    } else {
        loc.get(TextKey::PinDeleteFromGroup)
    };
    append_item(&menu, MF_STRING, CMD_PIN_DESTROY, destroy_label);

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
        let mem_line = if state.is_disk_backed {
            loc.get(TextKey::PinInfoDiskBacking).to_string()
        } else {
            loc.fmt1(TextKey::PinInfoMem, &mem_mb)
        };
        append_item(&info_sub, MF_STRING | MF_GRAYED, 0, &mem_line);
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn baked_nine_slice_shadow_has_transparent_core_and_smooth_perceptual_falloff() {
        let buf = bake_perceptual_shadow_9slice_bgra();
        assert_eq!(buf.len(), SHADOW_TEX_W * SHADOW_TEX_H * 4);

        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let off = (y * SHADOW_TEX_W + x) * 4;
            [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
        };

        // 1. 中心 32×32 图片占位区严格全透明，确保 0px 侵占图片像素
        let l = PIN_SHADOW_SIDE_PX as usize;
        let t = PIN_SHADOW_TOP_PX as usize;
        for y in t..(t + SHADOW_TEX_CORE) {
            for x in l..(l + SHADOW_TEX_CORE) {
                assert_eq!(
                    pixel(x, y),
                    [0, 0, 0, 0],
                    "中心图片区 ({x}, {y}) 存在阴影侵入"
                );
            }
        }

        // 2. 紧贴底边外缘 1px 处具备人因接触影峰值（α 约 0.25–0.40 抓眼不夸张），并随距离单调平滑衰减至极淡
        let mid_x = l + SHADOW_TEX_CORE / 2;
        let near_bottom = pixel(mid_x, t + SHADOW_TEX_CORE)[3];
        let mid_bottom = pixel(mid_x, t + SHADOW_TEX_CORE + 6)[3];
        let far_bottom = pixel(mid_x, SHADOW_TEX_H - 1)[3];
        assert!(
            (60..=105).contains(&near_bottom),
            "底边接触影峰值 alpha={near_bottom} 偏离人因克制区间"
        );
        assert!(near_bottom > mid_bottom && mid_bottom > far_bottom);
        assert!(far_bottom <= 8, "最外沿 alpha={far_bottom} 过大易产生硬切边");

        // 3. 预乘 Alpha 合法性校验（B/G/R 均 ≤ A）
        for px in buf.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }

        // 4. 刷新率半帧节拍与方向键高刷步进间隔换算校验
        assert_eq!(drag_min_interval_us_for_hz(60), 8_000);
        assert_eq!(drag_min_interval_us_for_hz(144), 3_472);
        assert_eq!(drag_min_interval_us_for_hz(240), 2_083);
        assert_eq!(key_move_frame_ms_for_hz(60), 16);
        assert_eq!(key_move_frame_ms_for_hz(120), 8);
        assert_eq!(key_move_frame_ms_for_hz(240), 8);
    }
}
