//! Direct2D / DirectWrite / DXGI 图形子域导出
//!
//! @description 对上层暴露纯 Safe 的 2D 矢量与文字画布抽象，屏蔽全部 COM / Direct3D11 / DirectComposition 细节
//! @author Ahxin
//! @date 2026-12-28

pub mod d2d;

pub use d2d::{Canvas2D, ColorRgba, D2dWindowSurface, FontWeight, TextAlign, TextStyle};
