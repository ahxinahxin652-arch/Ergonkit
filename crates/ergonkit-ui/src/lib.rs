//! Ergonkit 纯原生 Fluent 微控件引擎
//!
//! @description 基于 Win32 原生窗口、Win11 Mica 材质与 Direct2D/DirectWrite 构建的零外部运行时轻量 UI 控件内核，严格禁止 unsafe 代码
//! @author Ahxin
//! @date 2026-12-28

#![forbid(unsafe_code)]

pub mod theme;
pub mod widgets;
