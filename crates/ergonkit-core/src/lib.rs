//! Ergonkit 纯领域逻辑内核
//!
//! @description 承载坐标、时钟、动效规范、配置迁移、日志模型以及截图/手势/连点三大核心纯算法状态机；强制禁止 unsafe 且零 Windows 平台依赖
//! @author Ahxin
//! @date 2026-12-27

#![forbid(unsafe_code)]

pub mod clicker;
pub mod common;
pub mod gesture;
pub mod motion;
pub mod screenshot;
