//! GDI BitBlt 分显示器复用地块抓屏器（单趟融合 Alpha 写入，多屏削峰免死区）
//!
//! @description 按在线显示器逐屏执行原子 `BitBlt(SRCCOPY | CAPTUREBLT)`（单屏内零撕裂、跳过异形多屏不可见死区），
//!              全程仅复用单枚「最大单屏尺寸」的 32-bit 自顶向下 `CreateDIBSection`（双/三屏瞬时 DIB 峰值直降 50%–67%），
//!              并通过单趟融合拷贝同时完成像素写入与 Alpha=255 强制不透明；所有 GDI 句柄均由 RAII Drop 守卫托管
//! @author Ahxin
//! @date 2026-12-30

use std::ffi::c_void;
use std::mem::size_of;
use std::slice;

use ergonkit_core::common::{ErgonError, ErgonResult, MonitorInfo, PhysicalPoint, PhysicalRect};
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

/// 按在线显示器分块复用地块抓屏（多屏仅分配单枚最大单屏尺寸 DIB、零死区无效拷贝、单屏内原子无撕裂）
pub fn capture_monitors_gdi(
    monitors: &[MonitorInfo],
    virtual_bounds: PhysicalRect,
) -> ErgonResult<BgraImage> {
    if monitors.len() <= 1 {
        return capture_virtual_desktop_gdi(virtual_bounds);
    }

    let vw = virtual_bounds.width();
    let vh = virtual_bounds.height();
    if vw <= 0 || vh <= 0 {
        return Err(ErgonError::Graphics(String::from(
            "虚拟桌面宽高无效，无法执行分屏 GDI 抓屏",
        )));
    }

    let mut max_mw = 0i32;
    let mut max_mh = 0i32;
    for m in monitors {
        max_mw = max_mw.max(m.bounds.width());
        max_mh = max_mh.max(m.bounds.height());
    }
    if max_mw <= 0 || max_mh <= 0 {
        return capture_virtual_desktop_gdi(virtual_bounds);
    }

    // SAFETY: GetDC(None) 获取整个虚拟桌面只读屏幕 DC
    let raw_screen_dc = unsafe { GetDC(None) };
    if raw_screen_dc.is_invalid() || raw_screen_dc.0.is_null() {
        return Err(ErgonError::Graphics(String::from("GetDC(None) 返回空句柄")));
    }
    let screen_dc = ScreenDcGuard(raw_screen_dc);

    // SAFETY: 创建兼容内存 DC
    let raw_mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc.0)) };
    if raw_mem_dc.is_invalid() || raw_mem_dc.0.is_null() {
        return Err(ErgonError::Graphics(String::from(
            "CreateCompatibleDC 失败",
        )));
    }
    let mem_dc = MemoryDcGuard(raw_mem_dc);

    // 仅按最大单屏尺寸创建 1 枚可复用自顶向下 32-bit DIB（相比整张多屏外接矩形 DIB 峰值直降 50%–67%）
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: max_mw,
            biHeight: -max_mh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: bits_ptr 接收系统分配的复用单屏像素缓冲首地址，由 DibSectionGuard RAII 托管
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
    .map_err(|e| ErgonError::Graphics(format!("CreateDIBSection(Tiled) 失败: {e}")))?;

    if hbmp.is_invalid() || hbmp.0.is_null() || bits_ptr.is_null() {
        return Err(ErgonError::Graphics(String::from(
            "CreateDIBSection(Tiled) 返回无效位图指针",
        )));
    }
    let dib = DibSectionGuard(hbmp);

    // SAFETY: 选入复用 DIB 并在退出前恢复旧对象
    let old_obj = unsafe { SelectObject(mem_dc.0, dib.0.into()) };
    let _sel_guard = SelectedObjectGuard {
        hdc: mem_dc.0,
        old_obj,
    };

    let mut canvas = BgraImage::new_opaque_black(
        PhysicalPoint::new(virtual_bounds.left, virtual_bounds.top),
        vw as u32,
        vh as u32,
    )?;

    let dib_stride = (max_mw as usize) * 4;
    let dib_bytes_len = dib_stride.saturating_mul(max_mh as usize);
    // SAFETY: CreateDIBSection 保证 bits_ptr 至少包含 dib_stride * max_mh 字节有效可读内存
    let dib_slice = unsafe { slice::from_raw_parts(bits_ptr.cast::<u8>(), dib_bytes_len) };

    for m in monitors {
        let mw = m.bounds.width();
        let mh = m.bounds.height();
        if mw <= 0 || mh <= 0 {
            continue;
        }
        // SAFETY: 每块显示器单独一次原子 BitBlt（零单屏内撕裂、完全跳过多屏异形死区）
        unsafe {
            BitBlt(
                mem_dc.0,
                0,
                0,
                mw,
                mh,
                Some(screen_dc.0),
                m.bounds.left,
                m.bounds.top,
                SRCCOPY | CAPTUREBLT,
            )
            .map_err(|e| ErgonError::Graphics(format!("BitBlt(Monitor) 抓屏失败: {e}")))?;
        }
        // 单趟融合拷贝并强制 Alpha=255 写入虚拟桌面画布对应坐标（完整支持副屏负坐标）
        canvas.blit_sub_image(
            PhysicalPoint::new(m.bounds.left, m.bounds.top),
            mw as u32,
            mh as u32,
            dib_stride,
            dib_slice,
        );
    }

    Ok(canvas)
}

/// 捕获指定矩形区域（支持负坐标）为 32-bit BGRA 图像（单趟融合 Alpha 写入，免二次全屏遍历）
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
    // 单趟融合拷贝并强制 Alpha=255，省去独立二次整屏遍历带宽开销
    let mut pixels = vec![0u8; total_bytes];
    for (dst, src) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(raw_slice.as_chunks::<4>().0)
    {
        *dst = [src[0], src[1], src[2], 255];
    }

    BgraImage::from_bgra(
        PhysicalPoint::new(virtual_bounds.left, virtual_bounds.top),
        w as u32,
        h as u32,
        pixels,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::win32::enumerate_monitors;
    use ergonkit_core::common::virtual_desktop_bounds;

    #[test]
    fn tiled_monitor_gdi_capture_produces_opaque_full_virtual_bounds() {
        let monitors = enumerate_monitors();
        assert!(!monitors.is_empty());
        let vbounds = virtual_desktop_bounds(&monitors);
        let img = capture_monitors_gdi(&monitors, vbounds).unwrap();
        assert_eq!(img.bounds(), vbounds);
        // 抽样校验所有像素 Alpha 均为 255 不透明
        assert!(img
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(997)
            .all(|px| px[3] == 255));
    }
}
