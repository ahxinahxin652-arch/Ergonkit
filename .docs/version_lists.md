# Ergonkit 版本发布历史（Version Lists）

> 按版本号从高到低倒序记录每次迭代的新增、优化与修复内容（严格遵循 `.docs/code_regular.md` 规范）。

---

## v0.0.1（2026-12-27）· 小迭代（架构初始化）
### 新增（Added）
- **确定纯原生 Rust 架构选型与单进程零依赖交付路线（`Cargo.toml` / `.cargo/config.toml`）**：
  - 确立 100% 纯原生 Rust（`windows` crate + `+crt-static` 静态 CRT）技术栈，彻底排除 WebView2/Chromium 与外部运行时，目标产出绿色单文件 `Ergonkit.exe`；
  - 搭建 5-Crate 物理分层 Cargo Workspace 骨架：`ergonkit-core`（纯领域内核，`#![forbid(unsafe_code)]`）、`ergonkit-platform`（Win32/DXGI/Direct2D/Hook 适配层）、`ergonkit-ui`（Win11 Mica + Direct2D Fluent 微控件内核）、`ergonkit-features`（截图贴图/手势/连点/设置业务编排）与 `ergonkit-app`（应用入口与清单资源绑定）。
- **建立完整工程治理与分迭代文档体系（`AGENTS.md` / `.docs/` / `.logs/`）**：
  - 落地项目速查手册 [AGENTS.md](../AGENTS.md) 与强制开发规范 [.docs/code_regular.md](code_regular.md)（涵盖 SemVer、倒序 Changelog、中文 Rustdoc、内存与钩子安全红线、PE 产物校验门禁与两段式本地 Git 提交）；
  - 完成首版产品需求与技术架构文档 [.docs/PRD_v1.0.md](PRD_v1.0.md)（含 `v0.1.0` → `v1.3.0` 分迭代路线图）及 `.docs/project/` 下 5 份业务域活文档；
  - 建立 `.logs/` 诊断日志目录规范（无锁异步环形缓冲写盘、5 MB 滚动轮转、性能直方图、句柄/内存安全审计与崩溃保护）。
- **预置 Windows DPI 清单与发布校验门禁脚本（`assets/manifests/ergonkit.manifest` / `scripts/verify-artifacts.ps1`）**：
  - 预置 `PerMonitorV2` 高 DPI 感知与 Windows 10/11 兼容清单；
  - 编写 `verify-artifacts.ps1` 自动化校验 PE `FileVersion`/`ProductVersion`、清单嵌入、零外部 DLL 依赖（禁止 `VCRUNTIME140.dll`/`WebView2Loader.dll`）与 SHA-256 摘要。
