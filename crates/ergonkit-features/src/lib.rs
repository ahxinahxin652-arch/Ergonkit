//! Ergonkit 业务特性编排层
//!
//! @description 装配 ergonkit-core、ergonkit-platform 与 ergonkit-ui，实现截图贴图、鼠标手势、连点器与按需原生设置四大业务域（零 unsafe）
//! @author Ahxin
//! @date 2026-12-28

#![forbid(unsafe_code)]

pub mod clicker;
pub mod gesture;
pub mod screenshot;
pub mod settings;
