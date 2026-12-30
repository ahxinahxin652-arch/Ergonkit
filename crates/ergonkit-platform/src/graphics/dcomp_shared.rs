//! UI 线程按需懒加载共享的 Direct3D 11 / Direct2D 1.1 / DirectComposition GPU 后端
//!
//! @description 供截图遮罩（OverlayWindow）与所有桌面贴图（PinWindow）统一复用同一套 D3D11/D2D1/DComp 设备：
//!              1) 截图与贴图切换零重复驱动初始化、零驱动内存叠加；
//!              2) 自动优先硬件 D3D11 并无缝降级 WARP；
//!              3) 通过 `Rc<SharedDCompBackend>` + RAII `SharedDCompLease` 严格计数，杜绝 `Drop` 期间残留 COM 克隆导致 `Trim()` 提前失效；
//!                 销毁表面与归零设备时严格执行「`dcomp.Commit()` → 释放子 COM → `d3d_ctx.ClearState()+Flush()` → `IDXGIDevice3::Trim()`」逆序冲洗，
//!                 彻底消除关闭截图/贴图后长达 3–5 秒的驱动延迟内存滞留阶梯
//! @author Ahxin
//! @date 2026-12-30

use std::cell::RefCell;
use std::rc::Rc;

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
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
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
    d3d_device: Option<ID3D11Device>,
    d3d_ctx: Option<ID3D11DeviceContext>,
    dxgi_device: Option<IDXGIDevice>,
    dxgi_factory: Option<IDXGIFactory2>,
    d2d_factory: Option<ID2D1Factory1>,
    d2d_device: Option<ID2D1Device>,
    dwrite: Option<IDWriteFactory>,
    dcomp_device: Option<IDCompositionDevice>,
    max_texture_dim: u32,
}

impl SharedDCompBackend {
    fn create() -> ErgonResult<Self> {
        // SAFETY: 优先创建硬件 D3D11 设备与即时上下文（BGRA 支持），无 GPU/RDP 环境自动无缝回退 WARP
        unsafe {
            let create_d3d =
                |driver: D3D_DRIVER_TYPE| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
                    let mut dev = None;
                    let mut ctx = None;
                    D3D11CreateDevice(
                        None,
                        driver,
                        Default::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        Some(&mut ctx),
                    )?;
                    match (dev, ctx) {
                        (Some(d), Some(c)) => Ok((d, c)),
                        _ => Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                            -1,
                        ))),
                    }
                };

            let (d3d_device, d3d_ctx) = create_d3d(D3D_DRIVER_TYPE_HARDWARE)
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
                d3d_device: Some(d3d_device),
                d3d_ctx: Some(d3d_ctx),
                dxgi_device: Some(dxgi_device),
                dxgi_factory: Some(dxgi_factory),
                d2d_factory: Some(d2d_factory),
                d2d_device: Some(d2d_device),
                dwrite: Some(dwrite),
                dcomp_device: Some(dcomp_device),
                max_texture_dim,
            })
        }
    }

    /// 销毁某张 SwapChain / Visual 后立即向 DWM 提交解绑并冲洗 D3D11 延迟销毁队列与 DXGI 暂存显存
    fn flush_after_surface_release(&self) {
        // SAFETY: 按「DComp Commit → D3D11 ClearState + Flush → DXGI Trim」顺序立刻触发驱动同步回收
        unsafe {
            if let Some(dcomp) = self.dcomp_device.as_ref() {
                let _ = dcomp.Commit();
            }
            if let Some(ctx) = self.d3d_ctx.as_ref() {
                ctx.ClearState();
                ctx.Flush();
            }
            if let Some(dxgi) = self.dxgi_device.as_ref() {
                if let Ok(dev3) = dxgi.cast::<IDXGIDevice3>() {
                    dev3.Trim();
                }
            }
        }
    }
}

impl Drop for SharedDCompBackend {
    fn drop(&mut self) {
        // 严格按逆序先提交并释放全部高层 COM 对象，最后冲洗 D3D11 延迟销毁队列并执行 IDXGIDevice3::Trim()，
        // 避免在 DComp/D2D 引用尚存时提前调用 Trim 导致 20+ MB 驱动缓冲滞留 3–5 秒
        if let Some(dcomp) = self.dcomp_device.take() {
            // SAFETY: 末次提交确保 DWM 立刻释放跨进程 SwapChain 引用
            unsafe {
                let _ = dcomp.Commit();
            }
            drop(dcomp);
        }
        self.dwrite = None;
        self.d2d_device = None;
        self.d2d_factory = None;
        if let Some(ctx) = self.d3d_ctx.take() {
            // SAFETY: 清空即时上下文绑定并同步冲洗待销毁资源队列
            unsafe {
                ctx.ClearState();
                ctx.Flush();
            }
            drop(ctx);
        }
        self.dxgi_factory = None;
        if let Some(dxgi) = self.dxgi_device.take() {
            // SAFETY: 所有子 COM 已彻底归零，此时执行 Trim 可最大程度立即归还显存与驱动私有内存
            unsafe {
                if let Ok(dev3) = dxgi.cast::<IDXGIDevice3>() {
                    dev3.Trim();
                }
            }
            drop(dxgi);
        }
        self.d3d_device = None;
    }
}

struct SharedDCompSlot {
    backend: Rc<SharedDCompBackend>,
    active_refs: usize,
}

thread_local! {
    static SHARED_DCOMP: RefCell<Option<SharedDCompSlot>> = const { RefCell::new(None) };
}

/// 共享 DirectComposition GPU 后端的 RAII 租约
///
/// 通过 `Rc<SharedDCompBackend>` 零克隆借用全部共享 COM 设备；最后一个租约 `Drop` 时先清线程槽再立刻触发
/// `SharedDCompBackend::drop` 严格逆序冲洗释放，绝不产生残留 COM 引用拖延驱动内存回收。
pub struct SharedDCompLease {
    backend: Option<Rc<SharedDCompBackend>>,
    released: bool,
}

impl SharedDCompLease {
    /// 获取一份共享 DirectComposition GPU 后端租约（首次自动懒加载，后续零开销复用）
    pub fn acquire() -> ErgonResult<Self> {
        SHARED_DCOMP.with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                *slot = Some(SharedDCompSlot {
                    backend: Rc::new(SharedDCompBackend::create()?),
                    active_refs: 0,
                });
            }
            let Some(s) = slot.as_mut() else {
                return Err(ErgonError::Graphics(String::from("共享 GPU 后端未就绪")));
            };
            s.active_refs = s.active_refs.saturating_add(1);
            Ok(Self {
                backend: Some(Rc::clone(&s.backend)),
                released: false,
            })
        })
    }

    #[inline]
    fn backend_ref(&self) -> &SharedDCompBackend {
        // SAFETY/INVARIANT: 仅在 Drop 或 invalidate_and_release 之后才会 take() 为 None，存活期间必为 Some
        match self.backend.as_ref() {
            Some(b) => b,
            None => unreachable!("SharedDCompLease 存活期间 backend 必有效"),
        }
    }

    pub fn dxgi_device(&self) -> &IDXGIDevice {
        match self.backend_ref().dxgi_device.as_ref() {
            Some(d) => d,
            None => unreachable!("SharedDCompBackend 存活期间 dxgi_device 必有效"),
        }
    }

    pub fn dxgi_factory(&self) -> &IDXGIFactory2 {
        match self.backend_ref().dxgi_factory.as_ref() {
            Some(f) => f,
            None => unreachable!("SharedDCompBackend 存活期间 dxgi_factory 必有效"),
        }
    }

    pub fn d2d_factory(&self) -> &ID2D1Factory1 {
        match self.backend_ref().d2d_factory.as_ref() {
            Some(f) => f,
            None => unreachable!("SharedDCompBackend 存活期间 d2d_factory 必有效"),
        }
    }

    pub fn d2d_device(&self) -> &ID2D1Device {
        match self.backend_ref().d2d_device.as_ref() {
            Some(d) => d,
            None => unreachable!("SharedDCompBackend 存活期间 d2d_device 必有效"),
        }
    }

    pub fn dwrite(&self) -> &IDWriteFactory {
        match self.backend_ref().dwrite.as_ref() {
            Some(d) => d,
            None => unreachable!("SharedDCompBackend 存活期间 dwrite 必有效"),
        }
    }

    pub fn dcomp_device(&self) -> &IDCompositionDevice {
        match self.backend_ref().dcomp_device.as_ref() {
            Some(d) => d,
            None => unreachable!("SharedDCompBackend 存活期间 dcomp_device 必有效"),
        }
    }

    /// 当前 D3D11 Feature Level 支持的单张纹理最大边长（16384 或 8192）
    pub fn max_texture_dim(&self) -> u32 {
        self.backend_ref().max_texture_dim
    }

    /// 在窗口释放其专属 SwapChain / Visual 后立即调用：通知 DWM 立刻解绑并冲洗 D3D11 延迟销毁队列
    pub fn flush_after_surface_release(&self) {
        if let Some(b) = self.backend.as_ref() {
            b.flush_after_surface_release();
        }
    }

    /// 显卡设备丢失时销毁共享后端缓存并结束当前租约，以便紧随其后的 `acquire()` 重建全新设备
    pub fn invalidate_and_release(mut self) {
        self.released = true;
        let held = self.backend.take();
        let evicted = SHARED_DCOMP.with(|cell| cell.borrow_mut().take());
        drop(evicted);
        drop(held);
    }
}

impl Drop for SharedDCompLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let held = self.backend.take();
        let evicted = SHARED_DCOMP.with(|cell| {
            let mut slot = cell.borrow_mut();
            if let Some(s) = slot.as_mut() {
                s.active_refs = s.active_refs.saturating_sub(1);
                if s.active_refs == 0 {
                    return slot.take();
                }
            }
            None
        });
        if evicted.is_some() {
            // 先丢弃线程局部槽位，再丢弃本租约持有的最后一份 Rc，立刻触发 SharedDCompBackend::drop 完整逆序冲洗
            drop(evicted);
            drop(held);
        } else if let Some(b) = held {
            // 仍有其它贴图存活时仅冲洗刚释放的局部表面缓冲
            b.flush_after_surface_release();
            drop(b);
        }
    }
}

/// 查询当前 UI 线程共享 GPU 后端的活跃租约计数（用于诊断与测试验证零泄露）
pub fn shared_dcomp_active_refs() -> usize {
    SHARED_DCOMP.with(|cell| cell.borrow().as_ref().map_or(0, |s| s.active_refs))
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

        lease1.flush_after_surface_release();
        drop(lease1);
        assert_eq!(shared_dcomp_active_refs(), 1);

        drop(lease2);
        assert_eq!(shared_dcomp_active_refs(), 0);
    }
}
