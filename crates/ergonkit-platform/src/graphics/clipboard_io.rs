//! WIC PNG 编解码、剪贴板双格式（CF_DIBV5 + PNG）直发与本地快速存盘
//!
//! @description 将合成后的 32-bit BGRA 图像以 CF_DIBV5（自底向上，兼容微信/飞书/画图）与标准 PNG 双格式写入剪贴板，
//!              同时支持从剪贴板读取 PNG/DIB 供 F3 贴图，以及弹出原生保存对话框落盘 PNG
//! @author Ahxin
//! @date 2026-12-28

use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;
use std::slice;

use ergonkit_core::common::{ErgonError, ErgonResult, PhysicalPoint};
use ergonkit_core::screenshot::BgraImage;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BITMAPV5HEADER, BI_BITFIELDS, BI_RGB};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

use crate::win32::raii::{as_pcwstr, to_wide_null};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_DIBV5: u32 = 17;
/// 标准 sRGB 色彩空间标记（'sRGB'）
const LCS_SRGB: u32 = 0x7352_4742;

/// Win32 剪贴板打开锁 RAII 守卫（Drop 时自动 CloseClipboard）
struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: Option<HWND>) -> ErgonResult<Self> {
        // SAFETY: 打开当前桌面剪贴板，成功后由 Drop 配对调用 CloseClipboard
        unsafe { OpenClipboard(owner) }
            .map_err(|e| ErgonError::platform("OpenClipboard", Some(e.code().0 as u32), e.message()))?;
        Ok(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: 与成功打开的 OpenClipboard 严格配对
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// 查询系统剪贴板当前全局序列号（每次剪贴板内容变更严格递增，供快速截图后判断是否原位贴图）
pub fn clipboard_sequence_number() -> u32 {
    // SAFETY: GetClipboardSequenceNumber 为无锁只读系统查询
    unsafe { GetClipboardSequenceNumber() }
}

/// 获取系统注册的 `"PNG"` 剪贴板格式 ID
fn png_clipboard_format() -> u32 {
    let name = to_wide_null("PNG");
    // SAFETY: 注册或查询全局 PNG 剪贴板格式编号
    unsafe { RegisterClipboardFormatW(as_pcwstr(&name)) }
}

/// 使用系统内置 WIC 编码器将 `BgraImage` 编码为内存 PNG 字节流
pub fn encode_png_bytes(image: &BgraImage) -> ErgonResult<Vec<u8>> {
    // SAFETY: 创建内置 WIC 图像工厂与内存 HGlobal 流，编码为标准 PNG 容器
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| ErgonError::Graphics(format!("创建 WIC 工厂失败: {e}")))?;

        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .map_err(|e| ErgonError::Graphics(format!("CreateStreamOnHGlobal 失败: {e}")))?;

        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatPng, ptr::null())
            .map_err(|e| ErgonError::Graphics(format!("CreateEncoder(PNG) 失败: {e}")))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| ErgonError::Graphics(format!("Encoder::Initialize 失败: {e}")))?;

        let mut frame_opt: Option<IWICBitmapFrameEncode> = None;
        encoder
            .CreateNewFrame(&mut frame_opt, ptr::null_mut())
            .map_err(|e| ErgonError::Graphics(format!("CreateNewFrame 失败: {e}")))?;
        let frame = frame_opt
            .ok_or_else(|| ErgonError::Graphics(String::from("PNG FrameEncode 为空")))?;

        frame
            .Initialize(None)
            .map_err(|e| ErgonError::Graphics(format!("Frame::Initialize 失败: {e}")))?;
        frame
            .SetSize(image.width, image.height)
            .map_err(|e| ErgonError::Graphics(format!("Frame::SetSize 失败: {e}")))?;

        let mut pf: GUID = GUID_WICPixelFormat32bppBGRA;
        frame
            .SetPixelFormat(&mut pf)
            .map_err(|e| ErgonError::Graphics(format!("Frame::SetPixelFormat 失败: {e}")))?;

        frame
            .WritePixels(image.height, image.stride(), &image.pixels)
            .map_err(|e| ErgonError::Graphics(format!("Frame::WritePixels 失败: {e}")))?;
        frame
            .Commit()
            .map_err(|e| ErgonError::Graphics(format!("Frame::Commit 失败: {e}")))?;
        encoder
            .Commit()
            .map_err(|e| ErgonError::Graphics(format!("Encoder::Commit 失败: {e}")))?;

        let hglobal = GetHGlobalFromStream(&stream)
            .map_err(|e| ErgonError::Graphics(format!("GetHGlobalFromStream 失败: {e}")))?;
        let size = GlobalSize(hglobal);
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() || size == 0 {
            return Err(ErgonError::Graphics(String::from("读取 PNG 内存流失败")));
        }
        let raw_bytes = slice::from_raw_parts(ptr.cast::<u8>(), size);
        // 精确截断到 PNG IEND 块末尾（防止 GlobalAlloc 页对齐尾部冗余字节）
        let trimmed_len = find_png_iend_end(raw_bytes).unwrap_or(size);
        let result = raw_bytes[..trimmed_len].to_vec();
        let _ = GlobalUnlock(hglobal);
        Ok(result)
    }
}

fn find_png_iend_end(buf: &[u8]) -> Option<usize> {
    const IEND_SEQ: [u8; 8] = [0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82];
    buf.windows(8)
        .rposition(|w| w == IEND_SEQ)
        .map(|pos| pos + 8)
}

/// 将图像以 `CF_DIBV5` + `"PNG"` 双格式写入 Windows 剪贴板（兼容微信/飞书/钉钉/QQ/浏览器/Photoshop）
pub fn write_image_to_clipboard(owner: Option<HWND>, image: &BgraImage) -> ErgonResult<()> {
    let png_bytes = encode_png_bytes(image)?;
    let dib_bytes = build_bottom_up_dibv5_bytes(image);

    let _clip = ClipboardGuard::open(owner)?;
    // SAFETY: 已成功打开剪贴板，先清空再写入 DIBV5 与 PNG 两种全局移动内存块
    unsafe {
        EmptyClipboard().map_err(|e| {
            ErgonError::platform("EmptyClipboard", Some(e.code().0 as u32), e.message())
        })?;
    }

    set_clipboard_bytes(CF_DIBV5, &dib_bytes)?;
    let png_fmt = png_clipboard_format();
    if png_fmt != 0 {
        let _ = set_clipboard_bytes(png_fmt, &png_bytes);
    }
    Ok(())
}

/// 将纯文本（如放大镜拾取的 `#RRGGBB` 色值）写入系统剪贴板
pub fn write_text_to_clipboard(owner: Option<HWND>, text: &str) -> ErgonResult<()> {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * 2;
    // SAFETY: wide 为有效 u16 数组，按小端字节切片拷贝进 CF_UNICODETEXT 内存块
    let bytes = unsafe { slice::from_raw_parts(wide.as_ptr().cast::<u8>(), byte_len) };

    let _clip = ClipboardGuard::open(owner)?;
    // SAFETY: 清空当前剪贴板后写入 Unicode 文本
    unsafe {
        EmptyClipboard().map_err(|e| {
            ErgonError::platform("EmptyClipboard", Some(e.code().0 as u32), e.message())
        })?;
    }
    set_clipboard_bytes(CF_UNICODETEXT, bytes)
}

/// 从系统剪贴板读取图像（优先解码 `"PNG"` 保留透明通道，其次读取 `CF_DIBV5` / `CF_DIB`，供 F3 快捷贴图使用）
pub fn read_image_from_clipboard(owner: Option<HWND>) -> ErgonResult<BgraImage> {
    let png_fmt = png_clipboard_format();
    let _clip = ClipboardGuard::open(owner)?;

    // 1. 优先尝试读取 PNG 原始字节流并通过 WIC 解码为 32bppBGRA
    // SAFETY: 查询并读取剪贴板中已存在的内存句柄，只读锁存不释放系统托管句柄
    unsafe {
        if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
            if let Ok(handle) = GetClipboardData(png_fmt) {
                if let Some(bytes) = copy_hglobal_bytes(HGLOBAL(handle.0)) {
                    if let Ok(img) = decode_png_bytes(&bytes) {
                        return Ok(img);
                    }
                }
            }
        }

        // 2. 回退读取 CF_DIBV5 或标准 CF_DIB
        for fmt in [CF_DIBV5, CF_DIB] {
            if IsClipboardFormatAvailable(fmt).is_ok() {
                if let Ok(handle) = GetClipboardData(fmt) {
                    if let Some(bytes) = copy_hglobal_bytes(HGLOBAL(handle.0)) {
                        if let Ok(img) = decode_dib_bytes(&bytes) {
                            return Ok(img);
                        }
                    }
                }
            }
        }
    }

    Err(ErgonError::Graphics(String::from(
        "剪贴板中未找到可贴图的图像数据（PNG / DIB）",
    )))
}

/// 弹出原生 Windows 另存为对话框并将图像编码为 PNG 写入磁盘
pub fn prompt_and_save_png(
    owner: Option<HWND>,
    default_filename: &str,
    image: &BgraImage,
) -> ErgonResult<Option<PathBuf>> {
    let png_bytes = encode_png_bytes(image)?;

    let mut file_buf = vec![0u16; 520];
    let init_w: Vec<u16> = default_filename.encode_utf16().collect();
    let copy_len = init_w.len().min(file_buf.len() - 2);
    file_buf[..copy_len].copy_from_slice(&init_w[..copy_len]);

    // 双 NUL 结尾过滤器字符串："PNG 图像 (*.png)\0*.png\0\0"
    let mut filter: Vec<u16> = "PNG 图像 (*.png)".encode_utf16().collect();
    filter.push(0);
    filter.extend("*.png".encode_utf16());
    filter.push(0);
    filter.push(0);

    let def_ext = to_wide_null("png");
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner.unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrDefExt: as_pcwstr(&def_ext),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    // SAFETY: ofn 缓冲区生命周期完整覆盖同步模态对话框调用
    let accepted = unsafe { GetSaveFileNameW(&mut ofn) }.as_bool();
    if !accepted {
        return Ok(None);
    }

    let end = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    let chosen = PathBuf::from(String::from_utf16_lossy(&file_buf[..end]));
    fs::write(&chosen, &png_bytes)
        .map_err(|e| ErgonError::Io(format!("写入 PNG 文件失败: {e}")))?;
    Ok(Some(chosen))
}

fn build_bottom_up_dibv5_bytes(image: &BgraImage) -> Vec<u8> {
    let w = image.width as usize;
    let h = image.height as usize;
    let row_bytes = w * 4;
    let img_bytes = row_bytes * h;
    let hdr_size = size_of::<BITMAPV5HEADER>();

    let header = BITMAPV5HEADER {
        bV5Size: hdr_size as u32,
        bV5Width: image.width as i32,
        // 正高度表示标准自底向上 DIB，确保微信/飞书/画图 100% 正向粘贴不倒置
        bV5Height: image.height as i32,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: img_bytes as u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: LCS_SRGB,
        ..Default::default()
    };

    let mut out = Vec::with_capacity(hdr_size + img_bytes);
    // SAFETY: BITMAPV5HEADER 为 repr(C) POD 结构，按字节写入内存缓冲
    let hdr_slice =
        unsafe { slice::from_raw_parts((&header as *const BITMAPV5HEADER).cast::<u8>(), hdr_size) };
    out.extend_from_slice(hdr_slice);

    for y_rev in (0..h).rev() {
        let off = y_rev * row_bytes;
        if let Some(row) = image.pixels.get(off..off + row_bytes) {
            out.extend_from_slice(row);
        }
    }
    out
}

fn set_clipboard_bytes(format: u32, data: &[u8]) -> ErgonResult<()> {
    // SAFETY: 使用 GMEM_MOVEABLE 分配剪贴板共享内存；一旦 SetClipboardData 成功所有权移交操作系统，失败则手动 GlobalFree
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)).map_err(|e| {
            ErgonError::platform("GlobalAlloc", Some(e.code().0 as u32), e.message())
        })?;
        let dst = GlobalLock(hmem);
        if dst.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(ErgonError::platform("GlobalLock", None, "返回空指针"));
        }
        ptr::copy_nonoverlapping(data.as_ptr(), dst.cast::<u8>(), data.len());
        let _ = GlobalUnlock(hmem);

        if let Err(e) = SetClipboardData(format, Some(HANDLE(hmem.0))) {
            let _ = GlobalFree(Some(hmem));
            return Err(ErgonError::platform(
                "SetClipboardData",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    }
    Ok(())
}

unsafe fn copy_hglobal_bytes(hglobal: HGLOBAL) -> Option<Vec<u8>> {
    if hglobal.is_invalid() || hglobal.0.is_null() {
        return None;
    }
    // SAFETY: 只读锁定剪贴板系统持有的 HGLOBAL 并复制字节，不调用 GlobalFree
    unsafe {
        let size = GlobalSize(hglobal);
        if size == 0 {
            return None;
        }
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return None;
        }
        let out = slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(hglobal);
        Some(out)
    }
}

fn decode_png_bytes(bytes: &[u8]) -> ErgonResult<BgraImage> {
    // SAFETY: 将 PNG 字节写入内存流并由 WIC 解码且统一转换为 32bppBGRA
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| ErgonError::Graphics(format!("WIC 工厂初始化失败: {e}")))?;

        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|e| ErgonError::Graphics(format!("GlobalAlloc 失败: {e}")))?;
        let dst = GlobalLock(hmem);
        if dst.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(ErgonError::Graphics(String::from("GlobalLock 失败")));
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(hmem);

        let stream = match CreateStreamOnHGlobal(hmem, true) {
            Ok(s) => s,
            Err(e) => {
                let _ = GlobalFree(Some(hmem));
                return Err(ErgonError::Graphics(format!("CreateStreamOnHGlobal 失败: {e}")));
            }
        };

        let decoder = factory
            .CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|e| ErgonError::Graphics(format!("WIC 解码 PNG 失败: {e}")))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| ErgonError::Graphics(format!("WIC GetFrame 失败: {e}")))?;

        let mut w = 0u32;
        let mut h = 0u32;
        frame
            .GetSize(&mut w, &mut h)
            .map_err(|e| ErgonError::Graphics(format!("WIC GetSize 失败: {e}")))?;

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| ErgonError::Graphics(format!("CreateFormatConverter 失败: {e}")))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| ErgonError::Graphics(format!("FormatConverter::Initialize 失败: {e}")))?;

        let stride = w.saturating_mul(4);
        let mut pixels = vec![0u8; (stride as usize) * (h as usize)];
        converter
            .CopyPixels(ptr::null(), stride, &mut pixels)
            .map_err(|e| ErgonError::Graphics(format!("CopyPixels 失败: {e}")))?;

        BgraImage::from_bgra(PhysicalPoint::new(0, 0), w, h, pixels)
    }
}

fn decode_dib_bytes(bytes: &[u8]) -> ErgonResult<BgraImage> {
    if bytes.len() < size_of::<BITMAPINFOHEADER>() {
        return Err(ErgonError::Graphics(String::from("DIB 数据长度不足")));
    }
    // SAFETY: 已校验缓冲区至少包含一个完整 BITMAPINFOHEADER，使用 read_unaligned 安全读取
    let hdr: BITMAPINFOHEADER =
        unsafe { ptr::read_unaligned(bytes.as_ptr().cast::<BITMAPINFOHEADER>()) };

    let w = hdr.biWidth;
    let top_down = hdr.biHeight < 0;
    let h = hdr.biHeight.unsigned_abs();
    if w <= 0 || h == 0 || (hdr.biBitCount != 32 && hdr.biBitCount != 24) {
        return Err(ErgonError::Graphics(String::from("不支持的剪贴板 DIB 位深或尺寸")));
    }

    let mut pixel_offset = hdr.biSize as usize;
    if hdr.biCompression == BI_BITFIELDS.0 && hdr.biSize == size_of::<BITMAPINFOHEADER>() as u32 {
        pixel_offset += 12;
    } else if hdr.biCompression != BI_RGB.0 && hdr.biCompression != BI_BITFIELDS.0 {
        return Err(ErgonError::Graphics(String::from("不支持压缩格式的 DIB")));
    }

    let w_usize = w as usize;
    let h_usize = h as usize;
    let bpp = (hdr.biBitCount / 8) as usize;
    let src_row_stride = (w_usize * bpp).div_ceil(4) * 4;
    let mut out = vec![0u8; w_usize * h_usize * 4];

    for y in 0..h_usize {
        let src_y = if top_down { y } else { h_usize - 1 - y };
        let src_off = pixel_offset + src_y * src_row_stride;
        for x in 0..w_usize {
            let p_off = src_off + x * bpp;
            let dst_off = (y * w_usize + x) * 4;
            if let Some(sp) = bytes.get(p_off..p_off + bpp) {
                out[dst_off] = sp[0];
                out[dst_off + 1] = sp[1];
                out[dst_off + 2] = sp[2];
                out[dst_off + 3] = if bpp == 4 && sp[3] != 0 { sp[3] } else { 255 };
            }
        }
    }

    BgraImage::from_bgra(PhysicalPoint::new(0, 0), w as u32, h, out)
}
