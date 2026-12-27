//! Ergonkit Windows 系统与图形平台适配层
//!
//! @description 集中封装 Win32 托盘/热键/钩子/输入合成、DXGI/Direct2D 图形管线与无锁异步日志诊断；全仓库唯一允许 unsafe FFI 的边界
//! @author Ahxin
//! @date 2026-12-27

pub mod diagnostics;
pub mod graphics;
pub mod hooks;
pub mod win32;
