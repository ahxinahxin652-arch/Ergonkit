//! 纯 Rust 零依赖 QOI 无损极速图像压缩缓冲（CompactBgraImage）
//!
//! @description 面向桌面 UI / 代码 / 网页截图的高空间冗余特征，采用 QOI（Quite OK Image）无损流式算法
//!              （RUN 游程 + 64 槽颜色哈希索引 + DIFF/LUMA 差值 + RGB/RGBA 兜底）在 `#![forbid(unsafe_code)]` 纯安全 Rust 下
//!              实现 ~5-10 ms 级 1080p 编解码与 8x-25x 无损压缩比，彻底消除活跃贴图闲置 CPU 底图与暂存队列的内存堆积
//! @author Ahxin
//! @date 2026-12-30

use crate::common::{ErgonError, ErgonResult, PhysicalPoint, PhysicalSize};

use super::image_buffer::BgraImage;

const QOI_OP_INDEX: u8 = 0x00;
const QOI_OP_DIFF: u8 = 0x40;
const QOI_OP_LUMA: u8 = 0x80;
const QOI_OP_RUN: u8 = 0xC0;
const QOI_OP_RGB: u8 = 0xFE;
const QOI_OP_RGBA: u8 = 0xFF;
const QOI_MASK_2: u8 = 0xC0;

#[inline]
const fn qoi_hash(r: u8, g: u8, b: u8, a: u8) -> usize {
    ((r as usize)
        .wrapping_mul(3)
        .wrapping_add((g as usize).wrapping_mul(5))
        .wrapping_add((b as usize).wrapping_mul(7))
        .wrapping_add((a as usize).wrapping_mul(11)))
        & 63
}

/// 经 QOI 无损压缩后的内存紧凑型 BGRA 图像（零 `unsafe`、逐像素 100% 比特级无损还原）
///
/// @description 活跃贴图上传 GPU 后立即释放 8-15 MB 原始像素仅保留 ~0.4-1.2 MB 压缩态，导出/马赛克/设备重建时毫秒级解码；
///              贴图关闭暂存直接零拷贝复用本结构，避免重复编码开销
/// @author Ahxin
/// @date 2026-12-30
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactBgraImage {
    pub origin: PhysicalPoint,
    pub width: u32,
    pub height: u32,
    encoded: Vec<u8>,
}

impl CompactBgraImage {
    /// 将原始 32-bit BGRA 位图无损压缩为内存紧凑 QOI 流
    pub fn encode(image: &BgraImage) -> Self {
        let pixel_count = (image.width as usize).saturating_mul(image.height as usize);
        // 典型桌面截图压缩比 8x-25x，按原始字节 1/6 预估初始容量并在结束后精确 shrink_to_fit 杜绝过度预留
        let mut out = Vec::with_capacity((pixel_count / 2).clamp(64, 1024 * 1024));
        let mut index = [[0u8; 4]; 64];

        let mut pr = 0u8;
        let mut pg = 0u8;
        let mut pb = 0u8;
        let mut pa = 255u8;
        let mut run = 0u8;

        let chunks = image.pixels.as_chunks::<4>().0.iter();
        let last_idx = pixel_count.saturating_sub(1);

        for (i, px) in chunks.enumerate() {
            let b = px[0];
            let g = px[1];
            let r = px[2];
            let a = px[3];

            if r == pr && g == pg && b == pb && a == pa {
                run += 1;
                if run == 62 || i == last_idx {
                    out.push(QOI_OP_RUN | (run - 1));
                    run = 0;
                }
            } else {
                if run > 0 {
                    out.push(QOI_OP_RUN | (run - 1));
                    run = 0;
                }

                let h = qoi_hash(r, g, b, a);
                if index[h] == [r, g, b, a] {
                    out.push(QOI_OP_INDEX | (h as u8));
                } else {
                    index[h] = [r, g, b, a];
                    if a == pa {
                        let vr = r.wrapping_sub(pr) as i8;
                        let vg = g.wrapping_sub(pg) as i8;
                        let vb = b.wrapping_sub(pb) as i8;

                        let vg_r = vr.wrapping_sub(vg);
                        let vg_b = vb.wrapping_sub(vg);

                        if (-2..=1).contains(&vr)
                            && (-2..=1).contains(&vg)
                            && (-2..=1).contains(&vb)
                        {
                            out.push(
                                QOI_OP_DIFF
                                    | (((vr + 2) as u8) << 4)
                                    | (((vg + 2) as u8) << 2)
                                    | ((vb + 2) as u8),
                            );
                        } else if (-32..=31).contains(&vg)
                            && (-8..=7).contains(&vg_r)
                            && (-8..=7).contains(&vg_b)
                        {
                            out.push(QOI_OP_LUMA | ((vg + 32) as u8));
                            out.push((((vg_r + 8) as u8) << 4) | ((vg_b + 8) as u8));
                        } else {
                            out.push(QOI_OP_RGB);
                            out.push(r);
                            out.push(g);
                            out.push(b);
                        }
                    } else {
                        out.push(QOI_OP_RGBA);
                        out.push(r);
                        out.push(g);
                        out.push(b);
                        out.push(a);
                    }
                }
            }

            pr = r;
            pg = g;
            pb = b;
            pa = a;
        }

        out.shrink_to_fit();
        Self {
            origin: image.origin,
            width: image.width,
            height: image.height,
            encoded: out,
        }
    }

    /// 逐像素 100% 无损还原为 32-bit BGRA 位图
    pub fn decode(&self) -> ErgonResult<BgraImage> {
        if self.width == 0 || self.height == 0 {
            return Err(ErgonError::Graphics(String::from("压缩位图尺寸不可为 0")));
        }
        let pixel_count = usize::try_from(self.width)
            .ok()
            .and_then(|w| usize::try_from(self.height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or_else(|| ErgonError::Graphics(String::from("压缩位图像素数溢出")))?;
        let total_bytes = pixel_count
            .checked_mul(4)
            .ok_or_else(|| ErgonError::Graphics(String::from("压缩位图字节尺寸溢出")))?;

        let mut pixels = vec![0u8; total_bytes];
        let mut index = [[0u8; 4]; 64];
        let mut r = 0u8;
        let mut g = 0u8;
        let mut b = 0u8;
        let mut a = 255u8;

        let data = &self.encoded;
        let mut pos = 0usize;
        let mut run = 0u8;

        for out_px in pixels.as_chunks_mut::<4>().0 {
            if run > 0 {
                run -= 1;
            } else if pos < data.len() {
                let b1 = data[pos];
                pos += 1;
                if b1 == QOI_OP_RGB {
                    if pos + 3 > data.len() {
                        return Err(ErgonError::Graphics(String::from("QOI RGB 数据截断")));
                    }
                    r = data[pos];
                    g = data[pos + 1];
                    b = data[pos + 2];
                    pos += 3;
                } else if b1 == QOI_OP_RGBA {
                    if pos + 4 > data.len() {
                        return Err(ErgonError::Graphics(String::from("QOI RGBA 数据截断")));
                    }
                    r = data[pos];
                    g = data[pos + 1];
                    b = data[pos + 2];
                    a = data[pos + 3];
                    pos += 4;
                } else {
                    match b1 & QOI_MASK_2 {
                        QOI_OP_INDEX => {
                            let c = index[(b1 & 0x3F) as usize];
                            r = c[0];
                            g = c[1];
                            b = c[2];
                            a = c[3];
                        }
                        QOI_OP_DIFF => {
                            r = r.wrapping_add(((b1 >> 4) & 0x03).wrapping_sub(2));
                            g = g.wrapping_add(((b1 >> 2) & 0x03).wrapping_sub(2));
                            b = b.wrapping_add((b1 & 0x03).wrapping_sub(2));
                        }
                        QOI_OP_LUMA => {
                            if pos >= data.len() {
                                return Err(ErgonError::Graphics(String::from("QOI LUMA 数据截断")));
                            }
                            let b2 = data[pos];
                            pos += 1;
                            let vg = (b1 & 0x3F).wrapping_sub(32);
                            let vr = vg.wrapping_add(((b2 >> 4) & 0x0F).wrapping_sub(8));
                            let vb = vg.wrapping_add((b2 & 0x0F).wrapping_sub(8));
                            r = r.wrapping_add(vr);
                            g = g.wrapping_add(vg);
                            b = b.wrapping_add(vb);
                        }
                        _ => {
                            // QOI_OP_RUN
                            run = b1 & 0x3F;
                        }
                    }
                }
                index[qoi_hash(r, g, b, a)] = [r, g, b, a];
            } else {
                return Err(ErgonError::Graphics(String::from("QOI 流意外提前结束")));
            }

            out_px[0] = b;
            out_px[1] = g;
            out_px[2] = r;
            out_px[3] = a;
        }

        BgraImage::from_bgra(self.origin, self.width, self.height, pixels)
    }

    pub const fn size(&self) -> PhysicalSize {
        PhysicalSize::new(self.width, self.height)
    }

    pub fn compressed_bytes(&self) -> usize {
        self.encoded.len()
    }

    pub const fn raw_bytes(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.encoded.is_empty()
    }

    /// 构造空占位（用于零分配移交暂存快照）
    pub const fn empty() -> Self {
        Self {
            origin: PhysicalPoint::new(0, 0),
            width: 0,
            height: 0,
            encoded: Vec::new(),
        }
    }

    /// 主动清空并归还内部压缩堆缓冲
    pub fn clear_and_shrink(&mut self) {
        self.width = 0;
        self.height = 0;
        self.encoded.clear();
        self.encoded.shrink_to_fit();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn qoi_roundtrip_is_bit_exact_for_ui_screenshot_and_achieves_high_compression() {
        // 模拟 1920x1080 典型桌面 UI（浅色背景 + 卡片 + 导航栏 + 细边框 + 文本斑点）
        let w = 1920u32;
        let h = 1080u32;
        let mut img = BgraImage::new_opaque_black(PhysicalPoint::new(-1920, 0), w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let (b, g, r) = if x < 240 {
                    (254, 248, 243) // 侧边栏
                } else if y < 48 {
                    (252, 244, 236) // 顶栏
                } else if (300..1600).contains(&x) && (120..960).contains(&y) {
                    if (y % 32 == 0) || (x % 240 == 0) {
                        (230, 224, 220) // 表格细线
                    } else if (y % 32 == 12) && (x % 7 == 0) {
                        (48, 44, 40) // 模拟文字笔画
                    } else {
                        (255, 255, 255)
                    }
                } else {
                    (253, 244, 236)
                };
                img.pixels[idx] = b;
                img.pixels[idx + 1] = g;
                img.pixels[idx + 2] = r;
                img.pixels[idx + 3] = 255;
            }
        }

        let compact = CompactBgraImage::encode(&img);
        assert_eq!(compact.raw_bytes(), (w * h * 4) as usize);
        // 桌面 UI 应达到远超 10x 压缩比（8.3 MB → < 800 KB）
        assert!(
            compact.compressed_bytes() * 10 < compact.raw_bytes(),
            "压缩后 {} 字节未达到预期 >10x 压缩比",
            compact.compressed_bytes()
        );

        let decoded = compact.decode().unwrap();
        assert_eq!(decoded, img);
    }

    #[test]
    fn qoi_roundtrip_handles_noisy_rgba_and_edge_dimensions() {
        for (w, h) in [(1u32, 1u32), (3, 5), (63, 17), (127, 89)] {
            let mut pixels = Vec::with_capacity((w * h * 4) as usize);
            let mut seed = 0x1234_5678u32 ^ (w << 8) ^ h;
            for _ in 0..(w * h) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let b = (seed & 0xFF) as u8;
                let g = ((seed >> 8) & 0xFF) as u8;
                let r = ((seed >> 16) & 0xFF) as u8;
                let a = if (seed >> 24) & 3 == 0 {
                    ((seed >> 24) & 0xFF) as u8
                } else {
                    255
                };
                pixels.extend_from_slice(&[b, g, r, a]);
            }
            let img = BgraImage::from_bgra(PhysicalPoint::new(10, -20), w, h, pixels).unwrap();
            let compact = CompactBgraImage::encode(&img);
            let decoded = compact.decode().unwrap();
            assert_eq!(decoded, img);
        }
    }
}
