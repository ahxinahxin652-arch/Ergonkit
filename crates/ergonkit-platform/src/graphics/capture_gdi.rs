//! GDI BitBlt 全虚拟桌面兼容兜底抓屏器
//!
//! @description 基于 CreateDIBSection (32-bit 自顶向下 BGRA) + BitBlt(SRCCOPY | CAPTUREBLT) 一次性捕获全虚拟桌面，
//!              完整支持左侧/上方副屏负坐标，所有 GDI HDC / HBITMAP 均由 RAII Drop 守卫托管
//! @author Ahxin
//! @date 2026-12-28

use std::ffi::c_void;
use std::mem::size_of;
use std::slice;

use ergonkit_core::common::{ErgonError, ErgonResult, PhysicalPoint, PhysicalRect};
use ergonkit_core::screenshot::BgraImage;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};

struct ScreenDcGuard(HDC);

impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: 释放由 GetDC(None) 获取的桌面屏幕设备上下文
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemoryDcGuard(HDC);

impl Drop for MemoryDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: 删除由 CreateCompatibleDC 创建的内存设备上下文
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct DibSectionGuard(HBITMAP);

impl Drop for DibSectionGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: 删除由 CreateDIBSection 创建的独占位图句柄
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct SelectedObjectGuard {
    hdc: HDC,
    old_obj: HGDIOBJ,
}

impl Drop for SelectedObjectGuard {
    fn drop(&mut self) {
        if !self.hdc.is_invalid() && !self.old_obj.is_invalid() && !self.old_obj.0.is_null() {
            // SAFETY: 在销毁位图与内存 DC 前恢复原始选入对象，严格遵循 GDI 规范
            unsafe {
                let _ = SelectObject(self.hdc, self.old_obj);
            }
        }
    }
}

/// 捕获指定全虚拟桌面矩形（支持负坐标）为 32-bit BGRA 图像
pub fn capture_virtual_desktop_gdi(virtual_bounds: PhysicalRect) -> ErgonResult<BgraImage> {
    let w = virtual_bounds.width();
    let h = virtual_bounds.height();
    if w <= 0 || h <= 0 {
        return Err(ErgonError::Graphics(String::from(
            "虚拟桌面宽高无效，无法执行 GDI 抓屏",
        )));
    }

    // SAFETY: GetDC(None) 获取整个虚拟桌面的只读屏幕 DC，交由 ScreenDcGuard 自动 ReleaseDC
    let raw_screen_dc = unsafe { GetDC(None) };
    if raw_screen_dc.is_invalid() || raw_screen_dc.0.is_null() {
        return Err(ErgonError::Graphics(String::from("GetDC(None) 返回空句柄")));
    }
    let screen_dc = ScreenDcGuard(raw_screen_dc);

    // SAFETY: 创建与屏幕兼容的内存 DC，交由 MemoryDcGuard 自动 DeleteDC
    let raw_mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc.0)) };
    if raw_mem_dc.is_invalid() || raw_mem_dc.0.is_null() {
        return Err(ErgonError::Graphics(String::from(
            "CreateCompatibleDC 失败",
        )));
    }
    let mem_dc = MemoryDcGuard(raw_mem_dc);

    // biHeight 取负值表示自顶向下（Top-Down）排列，与 Direct2D / WIC 零翻转对齐
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: bmi 已完整初始化，bits_ptr 接收系统分配的像素缓冲首地址，位图句柄由 DibSectionGuard 托管
    let hbmp = unsafe {
        CreateDIBSection(
            Some(screen_dc.0),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
    }
    .map_err(|e| ErgonError::Graphics(format!("CreateDIBSection 失败: {e}")))?;

    if hbmp.is_invalid() || hbmp.0.is_null() || bits_ptr.is_null() {
        return Err(ErgonError::Graphics(String::from(
            "CreateDIBSection 返回无效位图指针",
        )));
    }
    let dib = DibSectionGuard(hbmp);

    // SAFETY: 将 DIB 位图选入内存 DC，由 SelectedObjectGuard 在作用域结束时先恢复旧对象再删位图
    let old_obj = unsafe { SelectObject(mem_dc.0, dib.0.into()) };
    let _sel_guard = SelectedObjectGuard {
        hdc: mem_dc.0,
        old_obj,
    };

    // SAFETY: 从虚拟桌面源起点（可为负坐标）一次性拷贝分层窗口合成画面至 DIB
    unsafe {
        BitBlt(
            mem_dc.0,
            0,
            0,
            w,
            h,
            Some(screen_dc.0),
            virtual_bounds.left,
            virtual_bounds.top,
            SRCCOPY | CAPTUREBLT,
        )
        .map_err(|e| ErgonError::Graphics(format!("BitBlt 抓屏失败: {e}")))?;
    }

    let total_bytes = (w as usize) * (h as usize) * 4;
    // SAFETY: CreateDIBSection 保证 bits_ptr 指向至少 w * h * 4 字节的有效可读内存
    let raw_slice = unsafe { slice::from_raw_parts(bits_ptr.cast::<u8>(), total_bytes) };
    let mut pixels = raw_slice.to_vec();
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    BgraImage::from_bgra(
        PhysicalPoint::new(virtual_bounds.left, virtual_bounds.top),
        w as u32,
        h as u32,
        pixels,
    )
}
