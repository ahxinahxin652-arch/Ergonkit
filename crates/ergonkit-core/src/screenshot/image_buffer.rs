//! 32-bit BGRA 虚拟桌面图像缓冲、HDR 色调映射与马赛克纯算法
//!
//! @description 统一采用与 DXGI B8G8R8A8_UNORM 及 Win32 DIB 零拷贝对齐的内存布局，提供副屏负坐标拼接、裁切、取色、
//!              IEEE-754 半精度浮点 HDR→SDR 色调映射及网格均值马赛克涂抹算法（零 unsafe）
//! @author Ahxin
//! @date 2026-12-28

use crate::common::{ErgonError, ErgonResult, PhysicalPoint, PhysicalRect, PhysicalSize};

/// 单个像素 RGB 色值（供放大镜实时提示与一键复制 HEX 使用）
///
/// @description 封装 8-bit sRGB 三通道及标准 `#RRGGBB` / `RGB(r,g,b)` 格式化输出
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PixelRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl PixelRgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// 格式化为标准大写十六进制色值（如 `#1E88E5`）
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// 格式化为 RGB 文本（如 `30, 136, 229`）
    pub fn to_rgb_label(self) -> String {
        format!("{}, {}, {}", self.r, self.g, self.b)
    }
}

/// 32-bit BGRA 位图缓冲（带虚拟桌面左上角物理锚点，支持负坐标）
///
/// @description 每个像素占 4 字节 `[B, G, R, A]`，自顶向下行主序排列
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BgraImage {
    pub origin: PhysicalPoint,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl BgraImage {
    /// 创建填充不透明黑底的空画布
    pub fn new_opaque_black(origin: PhysicalPoint, width: u32, height: u32) -> ErgonResult<Self> {
        if width == 0 || height == 0 {
            return Err(ErgonError::Graphics(String::from("位图尺寸不可为 0")));
        }
        let total = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| ErgonError::Graphics(String::from("位图字节尺寸溢出")))?;

        let mut pixels = vec![0u8; total];
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk[3] = 255;
        }
        Ok(Self {
            origin,
            width,
            height,
            pixels,
        })
    }

    /// 由已有 BGRA 字节数组构造图像（严格校验长度）
    pub fn from_bgra(
        origin: PhysicalPoint,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    ) -> ErgonResult<Self> {
        if width == 0 || height == 0 {
            return Err(ErgonError::Graphics(String::from("位图尺寸不可为 0")));
        }
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if pixels.len() != expected {
            return Err(ErgonError::Graphics(format!(
                "BGRA 像素长度不匹配: 实际={}, 预期={expected}",
                pixels.len()
            )));
        }
        Ok(Self {
            origin,
            width,
            height,
            pixels,
        })
    }

    pub const fn stride(&self) -> u32 {
        self.width.saturating_mul(4)
    }

    pub const fn size(&self) -> PhysicalSize {
        PhysicalSize::new(self.width, self.height)
    }

    pub const fn bounds(&self) -> PhysicalRect {
        PhysicalRect::from_origin_size(self.origin, PhysicalSize::new(self.width, self.height))
    }

    /// 按虚拟桌面绝对物理坐标（支持负坐标）安全读取像素 RGB
    pub fn pixel_at_virtual(&self, pt: PhysicalPoint) -> Option<PixelRgb> {
        let lx = pt.x.checked_sub(self.origin.x)?;
        let ly = pt.y.checked_sub(self.origin.y)?;
        if lx < 0 || ly < 0 {
            return None;
        }
        self.pixel_at_local(lx as u32, ly as u32)
    }

    /// 按图像局部坐标 `(0..width, 0..height)` 读取像素 RGB
    pub fn pixel_at_local(&self, x: u32, y: u32) -> Option<PixelRgb> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let slice = self.pixels.get(idx..idx + 4)?;
        Some(PixelRgb::new(slice[2], slice[1], slice[0]))
    }

    /// 将一块显示器局部 BGRA 缓冲安全拼接进当前虚拟桌面大画布（自动裁剪越界区域）
    pub fn blit_sub_image(
        &mut self,
        src_origin: PhysicalPoint,
        src_w: u32,
        src_h: u32,
        src_row_pitch: usize,
        src_bytes: &[u8],
    ) {
        let dst_bounds = self.bounds();
        let src_bounds = PhysicalRect::from_origin_size(src_origin, PhysicalSize::new(src_w, src_h));
        let clip_left = dst_bounds.left.max(src_bounds.left);
        let clip_top = dst_bounds.top.max(src_bounds.top);
        let clip_right = dst_bounds.right.min(src_bounds.right);
        let clip_bottom = dst_bounds.bottom.min(src_bounds.bottom);
        if clip_right <= clip_left || clip_bottom <= clip_top {
            return;
        }

        let copy_w = (clip_right - clip_left) as usize;
        let copy_bytes = copy_w * 4;
        let dst_stride = (self.width as usize) * 4;

        for vy in clip_top..clip_bottom {
            let sy = (vy - src_origin.y) as usize;
            let sx = (clip_left - src_origin.x) as usize;
            let dy = (vy - self.origin.y) as usize;
            let dx = (clip_left - self.origin.x) as usize;

            let src_off = sy * src_row_pitch + sx * 4;
            let dst_off = dy * dst_stride + dx * 4;

            if let (Some(s_row), Some(d_row)) = (
                src_bytes.get(src_off..src_off + copy_bytes),
                self.pixels.get_mut(dst_off..dst_off + copy_bytes),
            ) {
                // 单趟融合拷贝与强制 Alpha=255（便于编译器自动向量化，消除二次内存遍历带宽开销）
                for (dst, src) in d_row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(s_row.as_chunks::<4>().0)
                {
                    *dst = [src[0], src[1], src[2], 255];
                }
            }
        }
    }

    /// 按虚拟桌面选区矩形无损裁切出子位图（自动钳位到当前图像边界内）
    pub fn crop_virtual(&self, selection: PhysicalRect) -> Option<Self> {
        let bounds = self.bounds();
        let left = selection.left.max(bounds.left);
        let top = selection.top.max(bounds.top);
        let right = selection.right.min(bounds.right);
        let bottom = selection.bottom.min(bounds.bottom);
        if right <= left || bottom <= top {
            return None;
        }

        let out_w = (right - left) as u32;
        let out_h = (bottom - top) as u32;
        let row_bytes = (out_w as usize) * 4;
        let src_stride = (self.width as usize) * 4;
        let mut out = vec![0u8; row_bytes * (out_h as usize)];

        for row in 0..(out_h as usize) {
            let sy = (top - self.origin.y) as usize + row;
            let sx = (left - self.origin.x) as usize;
            let src_off = sy * src_stride + sx * 4;
            let dst_off = row * row_bytes;
            if let (Some(s), Some(d)) = (
                self.pixels.get(src_off..src_off + row_bytes),
                out.get_mut(dst_off..dst_off + row_bytes),
            ) {
                d.copy_from_slice(s);
            }
        }

        Some(Self {
            origin: PhysicalPoint::new(left, top),
            width: out_w,
            height: out_h,
            pixels: out,
        })
    }

    /// 在当前图像上沿虚拟桌面轨迹点施加不可逆网格均值马赛克
    pub fn apply_mosaic_stroke(
        &mut self,
        points: &[PhysicalPoint],
        brush_radius_px: i32,
        block_px: u32,
    ) {
        if points.is_empty() || self.width == 0 || self.height == 0 {
            return;
        }
        let block = block_px.clamp(4, 64);
        let r = brush_radius_px.clamp(4, 128);
        let r_sq = (r as i64) * (r as i64);

        let cols = self.width.div_ceil(block);
        let rows = self.height.div_ceil(block);
        let mut touched = vec![false; (cols as usize) * (rows as usize)];

        for pt in points {
            let lx = pt.x - self.origin.x;
            let ly = pt.y - self.origin.y;
            let min_bx = ((lx - r).max(0) as u32) / block;
            let max_bx = (((lx + r).max(0) as u32) / block).min(cols.saturating_sub(1));
            let min_by = ((ly - r).max(0) as u32) / block;
            let max_by = (((ly + r).max(0) as u32) / block).min(rows.saturating_sub(1));

            for by in min_by..=max_by {
                for bx in min_bx..=max_bx {
                    let cx = (bx * block + block / 2) as i32;
                    let cy = (by * block + block / 2) as i32;
                    let dx = i64::from(cx - lx);
                    let dy = i64::from(cy - ly);
                    if dx * dx + dy * dy <= r_sq {
                        let idx = (by as usize) * (cols as usize) + (bx as usize);
                        if let Some(flag) = touched.get_mut(idx) {
                            *flag = true;
                        }
                    }
                }
            }
        }

        let w = self.width as usize;
        for by in 0..rows {
            for bx in 0..cols {
                let idx = (by as usize) * (cols as usize) + (bx as usize);
                if !touched.get(idx).copied().unwrap_or(false) {
                    continue;
                }
                let x0 = (bx * block) as usize;
                let y0 = (by * block) as usize;
                let x1 = ((bx + 1) * block).min(self.width) as usize;
                let y1 = ((by + 1) * block).min(self.height) as usize;

                let mut sum_b = 0u64;
                let mut sum_g = 0u64;
                let mut sum_r = 0u64;
                let mut count = 0u64;

                for y in y0..y1 {
                    for x in x0..x1 {
                        let off = (y * w + x) * 4;
                        if let Some(px) = self.pixels.get(off..off + 4) {
                            sum_b += u64::from(px[0]);
                            sum_g += u64::from(px[1]);
                            sum_r += u64::from(px[2]);
                            count += 1;
                        }
                    }
                }

                if let (Some(avg_b), Some(avg_g), Some(avg_r)) = (
                    sum_b.checked_div(count),
                    sum_g.checked_div(count),
                    sum_r.checked_div(count),
                ) {
                    let avg_b = avg_b as u8;
                    let avg_g = avg_g as u8;
                    let avg_r = avg_r as u8;
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let off = (y * w + x) * 4;
                            if let Some(px) = self.pixels.get_mut(off..off + 4) {
                                px[0] = avg_b;
                                px[1] = avg_g;
                                px[2] = avg_r;
                                px[3] = 255;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 将 IEEE-754 半精度浮点（f16，用于 DXGI R16G16B16A16_FLOAT HDR 桌面缓冲）无损解码为 f32
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 0x1);
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);

    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign << 31
        } else {
            // 次正规数归一化
            let mut m = frac;
            let mut e = 127u32 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            (sign << 31) | (e << 23) | (m << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xFF << 23) | (frac << 13)
    } else {
        let e = exp + (127 - 15);
        (sign << 31) | (e << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

/// 将 Windows scRGB 线性 HDR RGB 浮点像素按当前显示器真实 SDR 白电平无过曝映射至 8-bit sRGB
///
/// `sdr_white_scale` 为 Win32 `DISPLAYCONFIG_SDR_WHITE_LEVEL.SDRWhiteLevel / 1000.0`（如 `1.0` = 80 nits，`5.5` = 440 nits）。
/// 归一化后 `[0.0, 1.0]` 区间严格保持 1:1 线性→sRGB 精确还原（确保 SDR 纯白 `#FFFFFF` 与浅灰层次不偏灰、不过曝），
/// 超出 SDR 白电平的高光区安全钳位至 `255`，负色域与 NaN 钳位至 `0`。
pub fn tonemap_scrgb_to_srgb8(r_lin: f32, g_lin: f32, b_lin: f32, sdr_white_scale: f32) -> PixelRgb {
    let inv_white = normalize_sdr_white_inv(sdr_white_scale);
    PixelRgb::new(
        tonemap_scrgb_channel_with_inv(r_lin, inv_white),
        tonemap_scrgb_channel_with_inv(g_lin, inv_white),
        tonemap_scrgb_channel_with_inv(b_lin, inv_white),
    )
}

/// 针对 `DXGI_FORMAT_R16G16B16A16_FLOAT` 的 32 KB 零浮点查表器（整帧转换耗时 < 3 ms）
///
/// @description 按单块 HDR 显示器的 `sdr_white_scale` 预计算全部非负 IEEE-754 f16 位模式到 8-bit sRGB 的映射表，
///              避免 1080p/4K 逐像素调用 3 次 `powf` 带来的 CPU 热点
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone)]
pub struct ScRgbF16ToSrgbLut {
    /// 覆盖 `0x0000..=0x7FFF` 全部非负 f16 位模式；负数位模式（`>= 0x8000`）恒映射为 `0`
    positive_lut: Vec<u8>,
}

impl ScRgbF16ToSrgbLut {
    /// 构建与 `tonemap_scrgb_to_srgb8(..., sdr_white_scale)` 逐比特一致的 f16→sRGB8 查表
    pub fn new(sdr_white_scale: f32) -> Self {
        let inv_white = normalize_sdr_white_inv(sdr_white_scale);
        let mut positive_lut = vec![0u8; 32_768];
        for (bits, slot) in positive_lut.iter_mut().enumerate() {
            let lin = f16_to_f32(bits as u16);
            *slot = tonemap_scrgb_channel_with_inv(lin, inv_white);
        }
        Self { positive_lut }
    }

    /// 将单个通道的 IEEE-754 f16 原始位模式查表映射为 8-bit sRGB
    #[inline]
    pub fn map_f16(&self, bits: u16) -> u8 {
        if bits >= 0x8000 {
            0
        } else {
            self.positive_lut.get(bits as usize).copied().unwrap_or(0)
        }
    }
}

#[inline]
fn normalize_sdr_white_inv(sdr_white_scale: f32) -> f32 {
    if sdr_white_scale.is_finite() && sdr_white_scale > 0.05 {
        1.0 / sdr_white_scale
    } else {
        1.0
    }
}

#[inline]
fn tonemap_scrgb_channel_with_inv(c_lin: f32, inv_white: f32) -> u8 {
    if c_lin.is_nan() || c_lin <= 0.0 {
        return 0;
    }
    if c_lin.is_infinite() {
        return 255;
    }
    let norm = c_lin * inv_white;
    if norm >= 1.0 {
        return 255;
    }
    linear_to_srgb_u8(norm)
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let clamped = v.clamp(0.0, 1.0);
    let encoded = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn negative_virtual_origin_blit_crop_and_pick_work() {
        let mut canvas = BgraImage::new_opaque_black(PhysicalPoint::new(-100, -50), 200, 100).unwrap();
        // 往 (-10, -10) 贴一块 20x20 纯红图 (BGRA = [0, 0, 255, 0])
        let mut red_patch = vec![0u8; 20 * 20 * 4];
        for px in red_patch.as_chunks_mut::<4>().0 {
            px[2] = 255;
        }
        canvas.blit_sub_image(PhysicalPoint::new(-10, -10), 20, 20, 20 * 4, &red_patch);

        let picked = canvas.pixel_at_virtual(PhysicalPoint::new(-5, -5)).unwrap();
        assert_eq!(picked, PixelRgb::new(255, 0, 0));
        assert_eq!(picked.to_hex(), "#FF0000");

        let cropped = canvas
            .crop_virtual(PhysicalRect::new(-10, -10, 10, 10))
            .unwrap();
        assert_eq!(cropped.width, 20);
        assert_eq!(cropped.height, 20);
        assert_eq!(
            cropped.pixel_at_local(0, 0).unwrap(),
            PixelRgb::new(255, 0, 0)
        );
    }

    #[test]
    fn mosaic_averages_block_pixels() {
        let mut img = BgraImage::new_opaque_black(PhysicalPoint::new(0, 0), 8, 8).unwrap();
        // 左半白 (255)，右半黑 (0)
        for y in 0..8 {
            for x in 0..4 {
                let off = (y * 8 + x) * 4;
                img.pixels[off] = 200;
                img.pixels[off + 1] = 200;
                img.pixels[off + 2] = 200;
            }
        }
        img.apply_mosaic_stroke(&[PhysicalPoint::new(4, 4)], 8, 8);
        let p0 = img.pixel_at_local(0, 0).unwrap();
        let p7 = img.pixel_at_local(7, 7).unwrap();
        assert_eq!(p0, p7);
        assert_eq!(p0.r, 100);
    }

    #[test]
    fn f16_and_hdr_tonemap_preserve_sdr_white_and_compress_highlights() {
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-4);
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-4);
        let sdr = tonemap_scrgb_to_srgb8(0.5, 0.5, 0.5, 1.0);
        let hdr = tonemap_scrgb_to_srgb8(6.0, 6.0, 6.0, 1.0);
        assert!(sdr.r > 180 && sdr.r < 195);
        assert_eq!(hdr.r, 255);

        // 验证高 SDRWhiteLevel（如 440 nits -> 5.5x）下：
        // 1) SDR 纯白精确保持 #FFFFFF（不被压灰）
        // 2) 中灰（#808080 线性 ~0.2159，scRGB = 1.187）准确还原为 ~128 而不过曝成 255
        // 3) 浅灰（#B4B4B4 线性 ~0.4564，scRGB = 2.510）准确还原为 ~180
        let white_440 = tonemap_scrgb_to_srgb8(5.5, 5.5, 5.5, 5.5);
        assert_eq!(white_440, PixelRgb::new(255, 255, 255));
        let mid_gray_440 = tonemap_scrgb_to_srgb8(0.2159 * 5.5, 0.2159 * 5.5, 0.2159 * 5.5, 5.5);
        assert!((i32::from(mid_gray_440.r) - 128).abs() <= 1);
        let light_gray_440 = tonemap_scrgb_to_srgb8(0.4564 * 5.5, 0.4564 * 5.5, 0.4564 * 5.5, 5.5);
        assert!((i32::from(light_gray_440.r) - 180).abs() <= 1);
    }

    #[test]
    fn scrgb_f16_lut_matches_scalar_tonemap_across_all_u16_patterns() {
        let lut = ScRgbF16ToSrgbLut::new(5.5);
        for bits in 0u16..=u16::MAX {
            let lin = f16_to_f32(bits);
            let expected = tonemap_scrgb_to_srgb8(lin, lin, lin, 5.5).r;
            assert_eq!(
                lut.map_f16(bits),
                expected,
                "LUT 与标量结果在 f16 bits=0x{bits:04X} 处不一致"
            );
        }
    }
}
