//! DXGI Desktop Duplication 极速抓屏（含 HDR 检测/色调映射与 GDI 无感自动降级）
//!
//! @description 通过 IDXGIOutput6 毫秒级探测 HDR 广色域输出；HDR 场景启用 DXGI Desktop Duplication（严格校验 LastPresentTime > 0
//!              避免首帧光标元数据空纹理黑屏）并执行 HDR→SDR 色调映射；常规 SDR 或静止桌面/混合显卡/RDP 场景走零黑屏极速 GDI BitBlt
//! @author Ahxin
//! @date 2026-12-28

use std::slice;

use ergonkit_core::common::{
    virtual_desktop_bounds, ErgonError, ErgonResult, LogDomain, LogLevel, MonitorInfo,
    PhysicalPoint,
};
use ergonkit_core::screenshot::{f16_to_f32, tonemap_scrgb_to_srgb8, BgraImage};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice3, IDXGIFactory1, IDXGIOutput1, IDXGIOutput6,
    IDXGIResource, DXGI_ERROR_NOT_FOUND, DXGI_OUTDUPL_FRAME_INFO,
};

use super::capture_gdi::capture_virtual_desktop_gdi;
use crate::diagnostics::AsyncLogger;
use crate::win32::SystemClock;

/// DXGI 跳过光标元数据空帧（LastPresentTime == 0）的最大重试次数
const DXGI_MAX_ACQUIRE_ATTEMPTS: usize = 4;
/// 单次 AcquireNextFrame 超时（毫秒）
const DXGI_FRAME_WAIT_TIMEOUT_MS: u32 = 16;

/// 抓屏结果与后端元数据
pub struct CaptureOutcome {
    pub image: BgraImage,
    pub used_dxgi: bool,
    pub hdr_tonemapped_outputs: u32,
    pub elapsed_ms: f64,
}

/// 极速捕获全虚拟桌面帧（HDR 启用 DXGI + 色调映射，常规 SDR 与异常/空帧自动走极速零黑屏 GDI）
pub fn capture_virtual_desktop(
    monitors: &[MonitorInfo],
    logger: &AsyncLogger,
) -> ErgonResult<CaptureOutcome> {
    let vbounds = virtual_desktop_bounds(monitors);
    if vbounds.is_empty() {
        return Err(ErgonError::Graphics(String::from("未检测到有效显示器拓扑")));
    }

    let clock = SystemClock::new();
    let start_qpc = clock.qpc_now();

    // 先以 < 1 ms 极速探测当前桌面是否存在 HDR 广色域显示器：
    // - 若有 HDR 显示器：必须优先走 DXGI + HDR→SDR 色调映射防止过曝发白，并严格跳过 LastPresentTime==0 黑帧；
    // - 若全为常规 SDR 显示器：直接走 CreateDIBSection + BitBlt（~10-20 ms 极速冻结、零首帧黑屏、零 D3D11 驱动常驻开销）。
    let has_hdr_output = detect_any_hdr_output();

    if has_hdr_output {
        match try_capture_all_outputs_dxgi(vbounds) {
            Ok((image, hdr_count)) => {
                let elapsed_ms = clock.elapsed_us(start_qpc, clock.qpc_now()) as f64 / 1000.0;
                let lvl = if elapsed_ms > 80.0 {
                    LogLevel::Warn
                } else {
                    LogLevel::Info
                };
                logger.log(
                    lvl,
                    LogDomain::Capture,
                    &format!(
                        "captured backend=dxgi_hdr capture_ms={elapsed_ms:.2} size={}x{} hdr_outputs={hdr_count}",
                        image.width, image.height
                    ),
                );
                return Ok(CaptureOutcome {
                    image,
                    used_dxgi: true,
                    hdr_tonemapped_outputs: hdr_count,
                    elapsed_ms,
                });
            }
            Err(reason) => {
                logger.log(
                    LogLevel::Warn,
                    LogDomain::Capture,
                    &format!("dxgi_hdr_fallback_to_gdi reason={reason}"),
                );
            }
        }
    }

    let image = capture_virtual_desktop_gdi(vbounds)?;
    let elapsed_ms = clock.elapsed_us(start_qpc, clock.qpc_now()) as f64 / 1000.0;
    let lvl = if elapsed_ms > 80.0 {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    logger.log(
        lvl,
        LogDomain::Capture,
        &format!(
            "captured backend=gdi capture_ms={elapsed_ms:.2} size={}x{} hdr_detected={has_hdr_output}",
            image.width, image.height
        ),
    );
    Ok(CaptureOutcome {
        image,
        used_dxgi: false,
        hdr_tonemapped_outputs: 0,
        elapsed_ms,
    })
}

/// 轻量只读探测当前在线显示器是否包含 HDR 广色域模式（不创建 D3D11 设备，耗时 < 1 ms）
fn detect_any_hdr_output() -> bool {
    // SAFETY: 只读枚举 DXGI 输出色彩空间描述，零 D3D11 设备初始化
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return false;
    };

    let mut adapter_idx = 0u32;
    loop {
        // SAFETY: 枚举适配器
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(_) => break,
        };
        adapter_idx += 1;

        let mut output_idx = 0u32;
        loop {
            // SAFETY: 枚举显示器输出
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(_) => break,
            };
            output_idx += 1;

            if let Ok(out6) = output.cast::<IDXGIOutput6>() {
                // SAFETY: 读取 DXGI_OUTPUT_DESC1::ColorSpace
                if let Ok(desc1) = unsafe { out6.GetDesc1() } {
                    if desc1.AttachedToDesktop.as_bool()
                        && matches!(
                            desc1.ColorSpace,
                            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                                | DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
                        )
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn try_capture_all_outputs_dxgi(
    vbounds: ergonkit_core::common::PhysicalRect,
) -> Result<(BgraImage, u32), String> {
    // SAFETY: 创建标准 DXGI 1.1 工厂用于枚举全部显卡适配器与活跃桌面输出
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1:{e}"))?;

    let mut canvas = BgraImage::new_opaque_black(
        PhysicalPoint::new(vbounds.left, vbounds.top),
        vbounds.width() as u32,
        vbounds.height() as u32,
    )
    .map_err(|e| e.to_string())?;

    let mut captured_outputs = 0u32;
    let mut hdr_outputs = 0u32;
    let mut adapter_idx = 0u32;

    loop {
        // SAFETY: 按索引顺序枚举系统适配器，直到返回 DXGI_ERROR_NOT_FOUND
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(format!("EnumAdapters1:{e}")),
        };
        adapter_idx += 1;

        // SAFETY: 无输出适配器直接跳过不创建 D3D11 设备
        if unsafe { adapter.EnumOutputs(0) }.is_err() {
            continue;
        }

        let (device, context) = create_d3d11_for_adapter(&adapter)?;
        let mut output_idx = 0u32;

        loop {
            // SAFETY: 枚举当前显卡上的所有物理显示器输出
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(format!("EnumOutputs:{e}")),
            };
            output_idx += 1;

            // SAFETY: 读取输出桌面坐标与 AttachedToDesktop 状态
            let desc = unsafe { output.GetDesc() }.map_err(|e| format!("Output::GetDesc:{e}"))?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }

            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| format!("cast_IDXGIOutput1:{e}"))?;

            let origin = PhysicalPoint::new(desc.DesktopCoordinates.left, desc.DesktopCoordinates.top);
            let is_hdr = capture_single_output(&device, &context, &output1, origin, &mut canvas)?;
            if is_hdr {
                hdr_outputs += 1;
            }
            captured_outputs += 1;
        }

        if let Ok(dxgi_dev) = device.cast::<IDXGIDevice3>() {
            // SAFETY: 线程安全的显存修剪提示
            unsafe {
                dxgi_dev.Trim();
            }
        }
    }

    if captured_outputs == 0 {
        return Err(String::from("no_attached_dxgi_output"));
    }

    Ok((canvas, hdr_outputs))
}

fn create_d3d11_for_adapter(
    adapter: &IDXGIAdapter1,
) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;

    // SAFETY: 指定非空 adapter 时驱动类型必须传 D3D_DRIVER_TYPE_UNKNOWN
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| format!("D3D11CreateDevice:0x{:08X}", e.code().0 as u32))?;
    }

    match (device, context) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(String::from("d3d11_null_device")),
    }
}

fn capture_single_output(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    output1: &IDXGIOutput1,
    desktop_origin: PhysicalPoint,
    canvas: &mut BgraImage,
) -> Result<bool, String> {
    // SAFETY: 基于所属显卡 D3D11 设备建立桌面复制会话，函数返回时自动释放绝不后台常驻
    let dupl = unsafe { output1.DuplicateOutput(device) }
        .map_err(|e| format!("DuplicateOutput:0x{:08X}", e.code().0 as u32))?;

    // 关键防黑屏：DXGI 新建会话后首帧常仅携带鼠标光标元数据（LastPresentTime == 0），此时桌面纹理全黑！
    // 必须跳过此类空帧直到获取到真正呈现的桌面图像（LastPresentTime > 0），否则立刻回退 GDI。
    let mut acquired_resource: Option<IDXGIResource> = None;
    for _attempt in 0..DXGI_MAX_ACQUIRE_ATTEMPTS {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;

        // SAFETY: 短超时获取桌面帧
        unsafe {
            dupl.AcquireNextFrame(DXGI_FRAME_WAIT_TIMEOUT_MS, &mut frame_info, &mut resource)
                .map_err(|e| format!("AcquireNextFrame:0x{:08X}", e.code().0 as u32))?;
        }

        if frame_info.LastPresentTime != 0 {
            acquired_resource = resource;
            break;
        }

        // 仅光标元数据更新的空帧：立即释放锁并继续等待真实画面帧
        // SAFETY: 释放本次 AcquireNextFrame 持有的帧锁
        unsafe {
            let _ = dupl.ReleaseFrame();
        }
    }

    let Some(res) = acquired_resource else {
        return Err(String::from("dxgi_no_present_frame_avoid_black"));
    };

    let copy_result = (|| -> Result<bool, String> {
        let src_tex: ID3D11Texture2D = res
            .cast()
            .map_err(|e| format!("cast_ID3D11Texture2D:{e}"))?;

        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: 读取捕获到的 GPU 桌面纹理格式与物理宽高
        unsafe {
            src_tex.GetDesc(&mut tex_desc);
        }

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: tex_desc.Width,
            Height: tex_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: tex_desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut staging_opt: Option<ID3D11Texture2D> = None;
        // SAFETY: 创建同尺寸只读 CPU Staging 纹理并由 GPU DMA 拷贝桌面纹理
        unsafe {
            device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
                .map_err(|e| format!("CreateStagingTex:{e}"))?;
        }
        let staging = staging_opt.ok_or_else(|| String::from("null_staging_tex"))?;

        // SAFETY: GPU 纹理整帧拷贝至 Staging 并映射至 CPU 只读地址空间
        unsafe {
            context.CopyResource(&staging, &src_tex);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Map 与下方 Unmap 严格成对执行
        unsafe {
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("MapStaging:{e}"))?;
        }

        let w = tex_desc.Width;
        let h = tex_desc.Height;
        let pitch = mapped.RowPitch as usize;
        let total_mapped = pitch.saturating_mul(h as usize);
        // SAFETY: Map 成功后 pData 在 Unmap 前指向至少 RowPitch * Height 字节有效可读缓冲
        let mapped_bytes =
            unsafe { slice::from_raw_parts(mapped.pData.cast::<u8>(), total_mapped) };

        let decode_res = match tex_desc.Format {
            DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
                canvas.blit_sub_image(desktop_origin, w, h, pitch, mapped_bytes);
                Ok(false)
            }
            DXGI_FORMAT_R16G16B16A16_FLOAT => {
                let converted = convert_hdr_f16_to_bgra8(mapped_bytes, w, h, pitch);
                canvas.blit_sub_image(desktop_origin, w, h, (w as usize) * 4, &converted);
                Ok(true)
            }
            DXGI_FORMAT_R10G10B10A2_UNORM => {
                let converted = convert_r10g10b10a2_to_bgra8(mapped_bytes, w, h, pitch);
                canvas.blit_sub_image(desktop_origin, w, h, (w as usize) * 4, &converted);
                Ok(true)
            }
            other => Err(format!("unsupported_dxgi_format:{}", other.0)),
        };

        // SAFETY: 映射读取完毕立即解除 Staging 映射
        unsafe {
            context.Unmap(&staging, 0);
        }
        decode_res
    })();

    // SAFETY: 无论拷贝成功或失败都必须配对释放 DXGI 桌面帧锁
    unsafe {
        let _ = dupl.ReleaseFrame();
    }
    copy_result
}

/// 将 HDR scRGB (R16G16B16A16_FLOAT) 缓冲区色调映射为标准 8-bit SDR BGRA
fn convert_hdr_f16_to_bgra8(src: &[u8], width: u32, height: u32, row_pitch: usize) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let row_off = y * row_pitch;
        for x in 0..w {
            let off = row_off + x * 8;
            if let Some(px) = src.get(off..off + 8) {
                let r16 = u16::from_le_bytes([px[0], px[1]]);
                let g16 = u16::from_le_bytes([px[2], px[3]]);
                let b16 = u16::from_le_bytes([px[4], px[5]]);
                let srgb = tonemap_scrgb_to_srgb8(
                    f16_to_f32(r16),
                    f16_to_f32(g16),
                    f16_to_f32(b16),
                    1.0,
                );
                let dst = (y * w + x) * 4;
                out[dst] = srgb.b;
                out[dst + 1] = srgb.g;
                out[dst + 2] = srgb.r;
                out[dst + 3] = 255;
            }
        }
    }
    out
}

/// 将 10-bit R10G10B10A2_UNORM 转换至 8-bit BGRA
fn convert_r10g10b10a2_to_bgra8(src: &[u8], width: u32, height: u32, row_pitch: usize) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let row_off = y * row_pitch;
        for x in 0..w {
            let off = row_off + x * 4;
            if let Some(px) = src.get(off..off + 4) {
                let packed = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                let r = ((packed & 0x3FF) >> 2) as u8;
                let g = (((packed >> 10) & 0x3FF) >> 2) as u8;
                let b = (((packed >> 20) & 0x3FF) >> 2) as u8;
                let dst = (y * w + x) * 4;
                out[dst] = b;
                out[dst + 1] = g;
                out[dst + 2] = r;
                out[dst + 3] = 255;
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::win32::enumerate_monitors;

    #[test]
    fn live_capture_produces_non_black_desktop_pixels() {
        let monitors = enumerate_monitors();
        assert!(!monitors.is_empty());
        let logger_guard = AsyncLogger::start(
            std::env::temp_dir().join("ergonkit_test_logs"),
            LogLevel::Info,
            1,
            1,
        );
        let outcome = capture_virtual_desktop(&monitors, &logger_guard.logger()).unwrap();
        assert!(outcome.image.width > 0 && outcome.image.height > 0);
        // 抽样检查整帧是否存在大量真实非黑桌面像素，彻底防止首帧空纹理黑屏回归
        let non_black = outcome
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(64)
            .filter(|px| px[0] > 4 || px[1] > 4 || px[2] > 4)
            .count();
        assert!(
            non_black > 50,
            "捕获结果疑似黑屏: non_black={non_black}, used_dxgi={}, elapsed_ms={:.2}",
            outcome.used_dxgi,
            outcome.elapsed_ms
        );
    }
}
