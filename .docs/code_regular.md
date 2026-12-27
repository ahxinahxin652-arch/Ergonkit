# Ergonkit 项目开发规范（Code Regular）

> 本规范为 Ergonkit Windows 原生效率工具集的强制开发约束（对标 Nuntia 工程治理体系并深度适配 Rust + Windows 原生交付标准），每次需求迭代、Bug 修复或架构重构均必须严格遵守。

---

## 一、语义化版本迭代规范（SemVer）

每次解决完一批需求或修复问题后，必须同步升级根目录 `Cargo.toml` 中的 `[workspace.metadata.ergonkit].version_code`（严格递增 +1）与 `[workspace.package].version`（格式：`X.Y.Z`）：

| 迭代级别 | 版本号变化示例 | 触发条件 |
| :--- | :--- | :--- |
| **小迭代（Patch）** | `v1.0.0` → `v1.0.1` | 修复小型 Bug、UI 细节优化、渲染/动效微调、体验打磨、日志补充或轻量设置项调整 |
| **中迭代（Minor）** | `v1.0.2` → `v1.1.0` | 新增或重构较大的核心业务模块或底层子系统（如新增「全局鼠标手势」模块、新增「鼠标连点器」模块、重写 DXGI HDR 抓屏管线等），且配置向后兼容 |
| **大迭代（Major）** | `v1.2.3` → `v2.0.0` | 架构级大重构、破坏性配置变更或新增重量级跨领域独立大模块 |

> **初始化阶段说明**：`v0.0.1` 为架构骨架与规范文档初始化，`v0.1.0` 为可运行托盘/热键/日志/原生设置底座；首个面向用户可用的完整核心里程碑（截图与贴图闭环）定版为 `v1.0.0`。

---

## 二、版本变更记录规范（Changelog）

1. 每次开发并验证完成后，**必须**将本次修改、新增、优化或修复内容同步记录到 `.docs/version_lists.md` 中。
2. 记录格式参考 GitHub Releases，**从上到下严格按高版本到低版本倒序排列**。
3. 每个版本条目须包含：版本号、发布日期、迭代类型标签，以及按 `新增 (Added)` / `优化 (Changed)` / `修复 (Fixed)` 分组的清晰变更说明（需标明涉及的核心模块/结构体名）。

---

## 三、代码注释、内存安全与架构质量规范

1. **关键模块与类型中文文档注释（Rustdoc）**：所有核心引擎、状态机、策略类、平台封装、UI 控件与工具类必须包含规范中文文档注释（`//!` 或 `///`），至少包含：
   - 模块/类型作用描述（`@description`）
   - 作者（`@author Ahxin`）
   - 创建日期（`@date YYYY-MM-DD`）
2. **内存安全与 `unsafe` 最小化红线**：
   - `ergonkit-core` 必须在 `lib.rs` 顶部声明 `#![forbid(unsafe_code)]`，禁止任何 Win32 API 或 `unsafe` 渗透入纯逻辑层；
   - `ergonkit-platform` 中每一处 `unsafe` 块必须紧跟中文 `// SAFETY:` 注释说明前置安全不变量；
   - 严禁手动裸调 `CloseHandle` / `DeleteObject` / `UnhookWindowsHookEx` 散落于业务流程中，所有系统句柄必须由 RAII `Drop` 守卫类型统一托管；
   - 严禁在 `ergonkit-core` / `ergonkit-features` 业务路径中使用 `.unwrap()` 处理可恢复运行时错误（测试代码除外），统一返回结构化 `Result<T, ErgonError>` 并记录上下文日志。
3. **纯原生 UI 与统一动效规范**：
   - 严禁引入 WebView2、Electron、Chromium 或外部脚本运行时；
   - 所有界面、工具栏与浮层的过渡动效须统一读取 `ergonkit_core::motion::MotionConfig`，保证干脆利落、无拖影、不卡顿；
   - 任何重型窗口（截图遮罩、设置页）关闭后必须彻底销毁底层渲染上下文并按策略触发 `IDXGIDevice3::Trim()`。
4. **Windows 系统分层适配与性能红线**：
   - Win10 (1903+) 与 Win11 的特性差异（如 Mica 材质、圆角属性 `DWMWA_WINDOW_CORNER_PREFERENCE`、高分辨计时器）、多屏负坐标、混合 DPI 及 UAC/UIPI 检测，必须统一收敛至 `ergonkit-platform`；
   - 低级钩子回调严格 `< 0.05 ms`（上限 `< 0.5 ms`），严禁 IO、进程句柄查询、阻塞锁或日志刷盘。
5. **全链路可观测性规范**：
   - 新增核心业务状态机、系统降级路径（如 DXGI→GDI）或关键性能热点时，须同步埋入结构化领域日志（`[APP]`/`[HOOK]`/`[CAPTURE]`/`[PIN]`/`[GESTURE]`/`[CLICKER]`/`[CONFIG]`/`[UI]`）与 QPC 耗时统计，确保 `.logs/` 日志可直接定位性能、业务与资源泄露问题。

---

## 四、Windows 产物编译、校验与发布交付规范

> 对标 Nuntia 的 APK 签名与 `aapt2` 门禁，防止交付缺运行库、DPI 模糊、版本号错乱或带警告隐患的可执行文件。

1. **零外部依赖静态 CRT 门禁**：
   - `.cargo/config.toml` 必须对 `x86_64-pc-windows-msvc` 开启 `-C target-feature=+crt-static`，确保产出的 `Ergonkit.exe` 不依赖目标机器预装 VC++ Redistributable（`VCRUNTIME140.dll`）。
2. **编译、单测与静态检查零警告门禁**：
   - 每次交付前必须全部通过：
     - `cargo test --workspace`（全部单元测试通过）
     - `cargo clippy --workspace --all-targets -- -D warnings`（零 Clippy 警告）
     - `cargo build --workspace`（Debug 零错误零警告）
     - `cargo build --release -p ergonkit-app`（Release 零错误零警告）
3. **PE 元数据、清单与依赖校验门禁（`scripts/verify-artifacts.ps1`）**：
   - 每次打包后必须运行 `scripts/verify-artifacts.ps1`，校验 Debug 与 Release 产物：
     - PE `FileVersion` 与 `ProductVersion` 严格匹配根目录 `Cargo.toml` 版本号；
     - 可执行文件已正确内嵌 `PerMonitorV2` DPI 清单（防高分屏发糊）；
     - PE 导入表仅包含 Windows 系统自带基础 DLL，**不包含** `VCRUNTIME140.dll`、`WebView2Loader.dll` 等外部依赖；
     - 输出文件体积与 SHA-256 摘要便于核验。
4. **证书与敏感文件安全**：
   - 若后续引入 Authenticode 代码签名证书，严禁将 `*.pfx`、`*.p12`、`*.cer`、`*.key`、`signing.properties` 提交至 Git 仓库（已在 `.gitignore` 屏蔽）。
5. **最终交付回复必附可点击产物路径链接**：
   - 每次完成可编译版本迭代打包并校验通过后，最终回复中**必须**直接给出本次产出的 Debug 与 Release 可执行文件可点击 `file:///` Markdown 跳转链接：
     - `[Ergonkit.exe (Debug)](file:///d:/Code/Project/MyTools/Ergonkit/target/debug/Ergonkit.exe)`
     - `[Ergonkit.exe (Release)](file:///d:/Code/Project/MyTools/Ergonkit/target/release/Ergonkit.exe)`

---

## 五、Git 版本自动提交规范（两段式提交）

每次完成一个版本并通过构建、测试与产物校验门禁后，**必须自动执行以下两段式本地 Git 提交**（默认不执行 `git push`，除非用户明确要求）：

1. **第 1 笔提交（业务代码、单测与文档变更）**：
   - 暂存并提交本次所有新增/修改的源码、单元测试、配置与 `.docs/` 文档（排除根目录 `Cargo.toml` 中的版本号升版变更），commit message 清晰概括本次迭代内容。
2. **第 2 笔提交（版本升级归档）**：
   - 单独暂存并提交根目录 `Cargo.toml` 的版本号升级变更，commit message **严格为本次版本号**（格式：`vX.Y.Z`，例如 `v0.1.0`、`v1.0.0`）。
   - 若根目录 `Cargo.toml` 同期包含新增依赖或 Workspace 配置修改，必须先将非版本号改动归入第 1 笔提交，确保第 2 笔版本号提交干净纯粹。
