//! UI 线程按需懒加载共享的 Direct3D 11 / Direct2D 1.1 / DirectComposition GPU 后端
//!
//! @description 供截图遮罩（OverlayWindow）与所有桌面贴图（PinWindow）统一复用同一套 D3D11/D2D1/DComp 设备：
//!              1) 截图与贴图切换零重复驱动初始化、零驱动内存叠加；
//!              2) 自动优先硬件 D3D11 并无缝降级 WARP；
//!              3) 通过 RAII `SharedDCompLease` 严格计数，最后一个窗口销毁时立即 `IDXGIDevice3::Trim()` 并彻底释放设备，
//!                 确保回归托盘静默态后常驻工作集 < 10 MB
//! @author Ahxin
//! @date 2026-12-30

use std::cell::RefCell;

use ergonkit_core::common::{ErgonError, ErgonResult};
use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};

struct SharedDCompBackend {
    _d3d_device: ID3D11Device,
    dxgi_device: IDXGIDevice,
    dxgi_factory: IDXGIFactory2,
    d2d_factory: ID2D1Factory1,
    d2d_device: ID2D1Device,
    dwrite: IDWriteFactory,
    dcomp_device: IDCompositionDevice,
    max_texture_dim: u32,
    active_refs: usize,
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
                .map_err(|e| ErgonError::Graphics(format!("共享 D3D11 设备初始化失败: {e}")))?;

            let feature_level = d3d_device.GetFeatureLevel();
            let max_texture_dim = if feature_level.0 >= D3D_FEATURE_LEVEL_11_0.0 {
                16_384
            } else {
                8_192
            };

            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| ErgonError::Graphics(format!("IDXGIDevice 转换失败: {e}")))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| ErgonError::Graphics(format!("GetAdapter 失败: {e}")))?;
            let dxgi_factory: IDXGIFactory2 = adapter
                .GetParent()
                .map_err(|e| ErgonError::Graphics(format!("IDXGIFactory2 获取失败: {e}")))?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| ErgonError::Graphics(format!("D2D1Factory1 失败: {e}")))?;
            let d2d_device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| ErgonError::Graphics(format!("ID2D1Device 失败: {e}")))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| ErgonError::Graphics(format!("DirectWrite 失败: {e}")))?;
            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| ErgonError::Graphics(format!("DirectComposition 失败: {e}")))?;

            Ok(Self {
                _d3d_device: d3d_device,
                dxgi_device,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dwrite,
                dcomp_device,
                max_texture_dim,
                active_refs: 0,
            })
        }
    }

    fn trim_gpu(&self) {
        // SAFETY: 通知 DXGI 驱动立即归还闲置显存缓冲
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

/// 共享 DirectComposition GPU 后端的 RAII 租约
///
/// 持有该租约期间可直接借用全部共享 COM 设备；`Drop` 自动递减计数、执行 `Trim()`，归零时彻底释放后端。
pub struct SharedDCompLease {
    pub dxgi_device: IDXGIDevice,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dwrite: IDWriteFactory,
    pub dcomp_device: IDCompositionDevice,
    max_texture_dim: u32,
    released: bool,
}

impl SharedDCompLease {
    /// 获取一份共享 DirectComposition GPU 后端租约（首次自动懒加载，后续零开销复用）
    pub fn acquire() -> ErgonResult<Self> {
        SHARED_DCOMP.with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                *slot = Some(SharedDCompBackend::create()?);
            }
            let Some(b) = slot.as_mut() else {
                return Err(ErgonError::Graphics(String::from("共享 GPU 后端未就绪")));
            };
            b.active_refs = b.active_refs.saturating_add(1);
            Ok(Self {
                dxgi_device: b.dxgi_device.clone(),
                dxgi_factory: b.dxgi_factory.clone(),
                d2d_factory: b.d2d_factory.clone(),
                d2d_device: b.d2d_device.clone(),
                dwrite: b.dwrite.clone(),
                dcomp_device: b.dcomp_device.clone(),
                max_texture_dim: b.max_texture_dim,
                released: false,
            })
        })
    }

    /// 当前 D3D11 Feature Level 支持的单张纹理最大边长（16384 或 8192）
    pub const fn max_texture_dim(&self) -> u32 {
        self.max_texture_dim
    }

    /// 显卡设备丢失时销毁共享后端缓存并结束当前租约，以便紧随其后的 `acquire()` 重建全新设备
    pub fn invalidate_and_release(mut self) {
        self.released = true;
        SHARED_DCOMP.with(|cell| {
            let mut slot = cell.borrow_mut();
            if let Some(b) = slot.as_ref() {
                b.trim_gpu();
            }
            *slot = None;
        });
    }
}

impl Drop for SharedDCompLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        SHARED_DCOMP.with(|cell| {
            let mut slot = cell.borrow_mut();
            if let Some(b) = slot.as_mut() {
                b.active_refs = b.active_refs.saturating_sub(1);
                b.trim_gpu();
                if b.active_refs == 0 {
                    *slot = None;
                }
            }
        });
    }
}

/// 查询当前 UI 线程共享 GPU 后端的活跃租约计数（用于诊断与测试验证零泄露）
pub fn shared_dcomp_active_refs() -> usize {
    SHARED_DCOMP.with(|cell| cell.borrow().as_ref().map_or(0, |b| b.active_refs))
}

/// 将 DXGI SwapChain 的 0 号后备缓冲绑定为 Direct2D 1.1 `ID2D1DeviceContext` 渲染目标（96 DPI 1:1 物理像素）
///
/// # Safety
/// 调用方须确保 `swap_chain` 与 `d2d_ctx` 均隶属于同一主 UI 线程共享的 D3D11/DXGI 设备，且未在 `BeginDraw` 内部调用。
pub unsafe fn bind_swap_chain_target(
    swap_chain: &IDXGISwapChain1,
    d2d_ctx: &ID2D1DeviceContext,
    alpha_mode: D2D1_ALPHA_MODE,
) -> ErgonResult<ID2D1Bitmap1> {
    // SAFETY: 调用方保证 swap_chain 与 d2d_ctx 属于同一 D3D11/DXGI 设备且在主 UI 线程调用
    unsafe {
        let surface: IDXGISurface = swap_chain
            .GetBuffer(0)
            .map_err(|e| ErgonError::Graphics(format!("SwapChain GetBuffer 失败: {e}")))?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: alpha_mode,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let target_bmp = d2d_ctx
            .CreateBitmapFromDxgiSurface(&surface, Some(&props))
            .map_err(|e| {
                ErgonError::Graphics(format!("CreateBitmapFromDxgiSurface 失败: {e}"))
            })?;
        d2d_ctx.SetTarget(&target_bmp);
        Ok(target_bmp)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn shared_dcomp_lease_refcounts_reuses_and_releases_on_last_drop() {
        assert_eq!(shared_dcomp_active_refs(), 0);
        let lease1 = SharedDCompLease::acquire().expect("硬件或 WARP DirectComposition 后端应成功创建");
        assert_eq!(shared_dcomp_active_refs(), 1);
        assert!(lease1.max_texture_dim() >= 8_192);

        let lease2 = SharedDCompLease::acquire().expect("第二次租约应复用同一后端");
        assert_eq!(shared_dcomp_active_refs(), 2);

        drop(lease1);
        assert_eq!(shared_dcomp_active_refs(), 1);

        drop(lease2);
        assert_eq!(shared_dcomp_active_refs(), 0);
    }
}
