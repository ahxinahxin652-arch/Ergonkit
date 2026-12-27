//! 无锁异步日志刷盘、性能直方图与内存句柄安全诊断子域
//!
//! @description 负责向 .logs/ 写入滚动日志、采样工作集与 GDI/USER 句柄并导出诊断快照
//! @author Ahxin
//! @date 2026-12-27
