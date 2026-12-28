//! 统一结构化错误定义
//!
//! @description 定义全工作区共享的结构化错误枚举 ErgonError 与结果别名，杜绝业务路径散落 unwrap/expect
//! @author Ahxin
//! @date 2026-12-28

use std::fmt;

/// Ergonkit 全链路结构化错误类型
///
/// @description 覆盖配置解析、热键冲突、平台 Win32 调用、图形渲染及文件 IO 异常
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErgonError {
    /// 配置文件解析、迁移或字段校验失败
    Config(String),
    /// 全局热键已被其他进程占用或参数无效
    HotkeyConflict {
        /// 热键名称或业务标识
        action: String,
        /// 人类可读快捷键文本
        shortcut: String,
    },
    /// 操作系统 Win32 API 或 COM 调用失败
    Platform {
        /// 失败的操作上下文
        context: String,
        /// 系统 HRESULT 或 Win32 错误码（如有）
        code: Option<u32>,
        /// 错误细节说明
        detail: String,
    },
    /// 图形设备（D3D11/DXGI/Direct2D/DirectWrite）初始化或渲染失败
    Graphics(String),
    /// 本地文件读写或目录创建失败
    Io(String),
    /// 已有实例运行
    AlreadyRunning,
}

impl ErgonError {
    /// 便捷构造平台层错误
    pub fn platform(context: impl Into<String>, code: Option<u32>, detail: impl Into<String>) -> Self {
        Self::Platform {
            context: context.into(),
            code,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for ErgonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "配置错误: {msg}"),
            Self::HotkeyConflict { action, shortcut } => {
                write!(f, "热键冲突({action}): {shortcut} 已被其他程序占用")
            }
            Self::Platform {
                context,
                code: Some(c),
                detail,
            } => write!(f, "系统接口失败[{context}] (0x{c:08X}): {detail}"),
            Self::Platform {
                context,
                code: None,
                detail,
            } => write!(f, "系统接口失败[{context}]: {detail}"),
            Self::Graphics(msg) => write!(f, "图形管线错误: {msg}"),
            Self::Io(msg) => write!(f, "文件读写错误: {msg}"),
            Self::AlreadyRunning => write!(f, "Ergonkit 已在后台运行"),
        }
    }
}

impl std::error::Error for ErgonError {}

/// Ergonkit 通用 Result 别名
pub type ErgonResult<T> = Result<T, ErgonError>;
