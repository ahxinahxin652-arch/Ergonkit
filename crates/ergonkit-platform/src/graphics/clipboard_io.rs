//! WIC PNG 编解码、剪贴板双格式（CF_DIBV5 + PNG）直发与本地快速存盘
//!
//! @description 将合成后的 32-bit BGRA 图像以 CF_DIBV5（自底向上，兼容微信/飞书/画图）与标准 PNG 双格式写入剪贴板，
//!              同时支持从剪贴板读取 PNG/DIB 供 F3 贴图，以及弹出原生保存对话框落盘 PNG
//! @author Ahxin
//! @date 2026-12-28

use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;

use ergonkit_core::common::{ErgonError, ErgonResult, PhysicalPoint, PhysicalRect};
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

/// 将选区物理矩形钳位至图像范围并换算为图像局部 `(x, y, width, height)`
fn clamp_region_to_local(
    image: &BgraImage,
    selection: PhysicalRect,
) -> ErgonResult<(usize, usize, u32, u32)> {
    let bounds = image.bounds();
    let left = selection.left.max(bounds.left);
    let top = selection.top.max(bounds.top);
    let right = selection.right.min(bounds.right);
    let bottom = selection.bottom.min(bounds.bottom);
    if right <= left || bottom <= top {
        return Err(ErgonError::Graphics(String::from("选区超出图像有效范围")));
    }
    let sx = (left - image.origin.x) as usize;
    let sy = (top - image.origin.y) as usize;
    let w = (right - left) as u32;
    let h = (bottom - top) as u32;
    Ok((sx, sy, w, h))
}

/// 使用系统内置 WIC 编码器将 `BgraImage` 完整图像编码为内存 PNG 字节流
pub fn encode_png_bytes(image: &BgraImage) -> ErgonResult<Vec<u8>> {
    encode_region_png_bytes(image, image.bounds())
}

/// 零整图裁剪拷贝地将 `BgraImage` 的指定虚拟桌面子矩形直接按行流式编码为 PNG 字节流
pub fn encode_region_png_bytes(
    image: &BgraImage,
    selection: PhysicalRect,
) -> ErgonResult<Vec<u8>> {
    let (sx, sy, out_w, out_h) = clamp_region_to_local(image, selection)?;
    let src_stride = image.stride() as usize;
    let row_bytes = (out_w as usize) * 4;

    // SAFETY: 创建内置 WIC 图像工厂与内存 HGlobal 流，按选区行切片零中间裁剪直接编码为标准 PNG 容器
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
            .SetSize(out_w, out_h)
            .map_err(|e| ErgonError::Graphics(format!("Frame::SetSize 失败: {e}")))?;

        let mut pf: GUID = GUID_WICPixelFormat32bppBGRA;
        frame
            .SetPixelFormat(&mut pf)
            .map_err(|e| ErgonError::Graphics(format!("Frame::SetPixelFormat 失败: {e}")))?;

        if sx == 0 && out_w == image.width {
            let start = sy * src_stride;
            let len = (out_h as usize) * src_stride;
            let rows = image
                .pixels
                .get(start..start + len)
                .ok_or_else(|| ErgonError::Graphics(String::from("PNG 选区切片越界")))?;
            frame
                .WritePixels(out_h, image.stride(), rows)
                .map_err(|e| ErgonError::Graphics(format!("Frame::WritePixels 失败: {e}")))?;
        } else {
            // 子矩形流式逐行直写 WIC，省去整张选区 ~8 MB crop_virtual 临时缓冲分配
            for row in 0..(out_h as usize) {
                let off = (sy + row) * src_stride + sx * 4;
                let line = image
                    .pixels
                    .get(off..off + row_bytes)
                    .ok_or_else(|| ErgonError::Graphics(String::from("PNG 选区行切片越界")))?;
                frame
                    .WritePixels(1, row_bytes as u32, line)
                    .map_err(|e| ErgonError::Graphics(format!("Frame::WritePixels(Row) 失败: {e}")))?;
            }
        }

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

/// 将完整图像以 `CF_DIBV5` + `"PNG"` 双格式写入 Windows 剪贴板（零中间 DIB `Vec` 拷贝）
pub fn write_image_to_clipboard(owner: Option<HWND>, image: &BgraImage) -> ErgonResult<()> {
    write_region_to_clipboard_returning_png(owner, image, image.bounds()).map(|_| ())
}

/// 将完整图像写入剪贴板并返回本次已编码好的 PNG 字节流（供分组持久化零重复编码直接复用）
pub fn write_image_to_clipboard_returning_png(
    owner: Option<HWND>,
    image: &BgraImage,
) -> ErgonResult<Vec<u8>> {
    write_region_to_clipboard_returning_png(owner, image, image.bounds())
}

/// 零整图裁剪、零中间 DIB `Vec` 直写剪贴板（将 `image` 内指定选区以 `CF_DIBV5` + `"PNG"` 双格式直发，削峰 ~16 MB）
pub fn write_region_to_clipboard(
    owner: Option<HWND>,
    image: &BgraImage,
    selection: PhysicalRect,
) -> ErgonResult<()> {
    write_region_to_clipboard_returning_png(owner, image, selection).map(|_| ())
}

/// 零整图裁剪直写剪贴板并零拷贝返还已编码的 PNG 字节流（避免分组持久化二次 WIC 编码，省 35–70 ms CPU）
pub fn write_region_to_clipboard_returning_png(
    owner: Option<HWND>,
    image: &BgraImage,
    selection: PhysicalRect,
) -> ErgonResult<Vec<u8>> {
    let png_bytes = encode_region_png_bytes(image, selection)?;
    let dib_hglobal = alloc_bottom_up_dibv5_hglobal(image, selection)?;

    let _clip = match ClipboardGuard::open(owner) {
        Ok(c) => c,
        Err(e) => {
            // SAFETY: 打开剪贴板失败时尚未移交所有权，立即释放 HGLOBAL 防泄露
            unsafe {
                let _ = GlobalFree(Some(dib_hglobal));
            }
            return Err(e);
        }
    };

    // SAFETY: 已成功打开剪贴板，先清空再将直写好的 DIBV5 HGLOBAL 与 PNG 写入剪贴板
    unsafe {
        if let Err(e) = EmptyClipboard() {
            let _ = GlobalFree(Some(dib_hglobal));
            return Err(ErgonError::platform(
                "EmptyClipboard",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
        if let Err(e) = SetClipboardData(CF_DIBV5, Some(HANDLE(dib_hglobal.0))) {
            let _ = GlobalFree(Some(dib_hglobal));
            return Err(ErgonError::platform(
                "SetClipboardData(CF_DIBV5)",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    }

    let png_fmt = png_clipboard_format();
    if png_fmt != 0 {
        let _ = set_clipboard_bytes(png_fmt, &png_bytes);
    }
    Ok(png_bytes)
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

/// 弹出原生 Windows 另存为对话框并将整张图像编码为 PNG 写入磁盘
pub fn prompt_and_save_png(
    owner: Option<HWND>,
    default_filename: &str,
    image: &BgraImage,
) -> ErgonResult<Option<PathBuf>> {
    prompt_and_save_region_png(owner, default_filename, image, image.bounds())
}

/// 弹出原生 Windows 另存为对话框并将选区子矩形零中间裁剪地编码为 PNG 写入磁盘
pub fn prompt_and_save_region_png(
    owner: Option<HWND>,
    default_filename: &str,
    image: &BgraImage,
    selection: PhysicalRect,
) -> ErgonResult<Option<PathBuf>> {
    let png_bytes = encode_region_png_bytes(image, selection)?;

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

/// 直接在单个 `GMEM_MOVEABLE` `HGLOBAL` 内构建自底向上 `BITMAPV5HEADER` + 选区像素（彻底省去 8MB 中间 `Vec` 与二次拷贝）
fn alloc_bottom_up_dibv5_hglobal(
    image: &BgraImage,
    selection: PhysicalRect,
) -> ErgonResult<HGLOBAL> {
    let (sx, sy, out_w, out_h) = clamp_region_to_local(image, selection)?;
    let w = out_w as usize;
    let h = out_h as usize;
    let row_bytes = w * 4;
    let img_bytes = row_bytes
        .checked_mul(h)
        .ok_or_else(|| ErgonError::Graphics(String::from("DIBV5 图像字节数溢出")))?;
    let hdr_size = size_of::<BITMAPV5HEADER>();
    let total_bytes = hdr_size
        .checked_add(img_bytes)
        .ok_or_else(|| ErgonError::Graphics(String::from("DIBV5 总字节数溢出")))?;

    let header = BITMAPV5HEADER {
        bV5Size: hdr_size as u32,
        bV5Width: out_w as i32,
        // 正高度表示标准自底向上 DIB，确保微信/飞书/画图 100% 正向粘贴不倒置
        bV5Height: out_h as i32,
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

    let src_stride = image.stride() as usize;
    // SAFETY: 一次性分配总长 hdr_size + img_bytes 的 HGLOBAL，写入头与倒置选区扫描行后立即解锁交由调用方移交剪贴板
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_bytes.max(1)).map_err(|e| {
            ErgonError::platform("GlobalAlloc(DIBV5)", Some(e.code().0 as u32), e.message())
        })?;
        let dst_raw = GlobalLock(hmem);
        if dst_raw.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(ErgonError::platform("GlobalLock(DIBV5)", None, "返回空指针"));
        }
        let dst_bytes = dst_raw.cast::<u8>();
        ptr::copy_nonoverlapping(
            (&header as *const BITMAPV5HEADER).cast::<u8>(),
            dst_bytes,
            hdr_size,
        );

        let mut dst_row_ptr = dst_bytes.add(hdr_size);
        for row_idx in 0..h {
            let src_y = sy + (h - 1 - row_idx);
            let src_off = src_y * src_stride + sx * 4;
            if let Some(src_row) = image.pixels.get(src_off..src_off + row_bytes) {
                ptr::copy_nonoverlapping(src_row.as_ptr(), dst_row_ptr, row_bytes);
            }
            dst_row_ptr = dst_row_ptr.add(row_bytes);
        }
        let _ = GlobalUnlock(hmem);
        Ok(hmem)
    }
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

/// 从本地 PNG 文件按需解码为 32-bit BGRA 位图（供持久化分组画册毫秒级按需加载）
pub fn read_png_file(path: &Path) -> ErgonResult<BgraImage> {
    let bytes = fs::read(path)
        .map_err(|e| ErgonError::Io(format!("读取分组图片失败 {}: {e}", path.display())))?;
    decode_png_bytes(&bytes)
}

/// 将内存 PNG 字节流通过系统 WIC 解码为 32-bit BGRA 位图
pub fn decode_png_bytes(bytes: &[u8]) -> ErgonResult<BgraImage> {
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::win32::ComGuard;

    #[test]
    fn region_dibv5_and_png_encoding_are_pixel_exact_on_subrect_without_full_crop() {
        let _com = ComGuard::init_sta().ok();
        let w = 120u32;
        let h = 80u32;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                pixels[off] = ((x * 2) & 0xFF) as u8;
                pixels[off + 1] = ((y * 3) & 0xFF) as u8;
                pixels[off + 2] = ((x + y) & 0xFF) as u8;
                pixels[off + 3] = 255;
            }
        }
        // 含负坐标虚拟桌面，选区紧贴右下角边界（测试 sx > 0 且 sy + out_h == h 边界行切片）
        let full = BgraImage::from_bgra(PhysicalPoint::new(-50, -30), w, h, pixels).unwrap();
        let sub_rect = PhysicalRect::new(-10, 10, 70, 50); // local x=40..120 (80), y=40..80 (40)
        let mut expected = full.crop_virtual(sub_rect).unwrap();
        expected.origin = PhysicalPoint::new(0, 0);

        let png = encode_region_png_bytes(&full, sub_rect).unwrap();
        let decoded_png = decode_png_bytes(&png).unwrap();
        assert_eq!(decoded_png, expected);

        let hmem = alloc_bottom_up_dibv5_hglobal(&full, sub_rect).unwrap();
        // SAFETY: 仅在测试内读取后立刻释放由本测试独占的 HGLOBAL
        let dib_bytes = unsafe {
            let bytes = copy_hglobal_bytes(hmem).unwrap();
            let _ = GlobalFree(Some(hmem));
            bytes
        };
        let decoded_dib = decode_dib_bytes(&dib_bytes).unwrap();
        assert_eq!(decoded_dib, expected);
    }
}
