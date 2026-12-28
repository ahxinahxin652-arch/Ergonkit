# AGENTS.md — Ergonkit Windows 项目速查手册

> 纯本地离线、纯原生零外部依赖的 Windows 后台常驻效率工具集（单进程单文件 `Ergonkit.exe`），整合「极速截图与桌面贴图（Snipaste 级）+ 全局鼠标手势（WGestures 级）+ 高精度鼠标连点器」，核心原则：**极速响应、极低常驻内存、编译期内存安全、原生 Fluent 极简美学**。

## 技术栈与版本

- **语言与构建**：原生 Rust（`edition = "2021"`，`stable-x86_64-pc-windows-msvc`）；`.cargo/config.toml` 启用 `+crt-static` 静态链接 CRT，产出绿色单文件 `Ergonkit.exe`（支持 Win10 1903+ / Win11，零外部运行库依赖）
- **版本真源**：根目录 `Cargo.toml` 的 `[workspace.package].version` 与 `[workspace.metadata.ergonkit].version_code`（同步嵌入 PE `VERSIONINFO`）
- **系统与图形栈**：官方 `windows` crate 直调 Win32、DXGI Desktop Duplication、D3D11、Direct2D 1.1、DirectWrite、DirectComposition、WIC、UI Automation 及 `WH_MOUSE_LL` / `WH_KEYBOARD_LL`
- **纯原生 UI**：零 WebView2/Electron/Chromium；统一采用 Win32 原生窗 + Win11 Mica（Win10 降级纯色）+ 自研 Direct2D/DirectWrite 微控件（`ergonkit-ui`）
- **观测与校验**：无锁有界 MPSC 异步日志（`.logs/`，5 MB × 5 轮转）+ 三维度诊断快照；测试与门禁走 `cargo test` + `cargo clippy -- -D warnings` + `scripts/verify-artifacts.ps1`

## Workspace 目录结构

依赖单向：`app → features → {ui, platform, core}`，`ui → {platform, core}`，`platform → core`。

- `crates/ergonkit-core/`：**纯领域内核（强制 `#![forbid(unsafe_code)]`，严禁依赖 `windows` crate 或 OS IO）** — `common/`（强类型坐标 `PhysicalPoint`/`DipRect`、`Clock`、`AppConfig`/`ConfigMigrator`、日志与诊断格式化）、`motion/`（`MotionConfig`）、`screenshot/`（多屏归一化、吸附、标注与 `UndoRedoStack`、贴图状态机）、`gesture/`（轨迹识别 `GestureRecognizer`、死区、黑名单与规则引擎）、`clicker/`（状态机、定频/确定性抖动调度与急停）
- `crates/ergonkit-platform/`：**唯一允许 `unsafe` FFI 的系统适配层** — `win32/`（单实例、自启/计划任务提权、托盘与全局暂停、热键、`SendInput`、`ForegroundTracker`、原子写盘）、`hooks/`（高优先级低级钩子线程、无锁 SPSC、RAII 卸载）、`graphics/`（DXGI/HDR→SDR/GDI 降级抓屏、D2D/DComp、WIC/剪贴板 `CF_DIBV5`+PNG、UIA 探测）、`diagnostics/`（异步日志线程、QPC 直方图、内存/句柄采样、快照导出）
- `crates/ergonkit-ui/`：**纯原生 Fluent 微控件与主题** — `theme/`（深浅色跟随、Mica/降级配色、`MotionConfig`）、`widgets/`（Toggle/Card/Button/Slider/HotkeyBox/Tabs/ScrollList 等）
- `crates/ergonkit-features/`：**业务编排层** — `screenshot/`（截图会话、标注栏、`PinWindowManager`）、`gesture/`（右键仲裁/滚轮扩展、尾迹 HUD、动作执行）、`clicker/`（高分辨计时器连点线程、急停、运行期迷你条）、`settings/`（按需设置窗与诊断面板）
- `crates/ergonkit-app/`：`Ergonkit.exe` 入口、模块装配、Panic 紧急解钩与资源绑定（`build.rs` 注入 `ergonkit.manifest` 与 `VERSIONINFO`）
- `assets/manifests/ergonkit.manifest`：`PerMonitorV2` + Win10/11 兼容 + `asInvoker` 清单
- `scripts/verify-artifacts.ps1`：PE 版本、清单、零外部 DLL 依赖与体积/SHA-256 门禁脚本
- `.docs/` & `.logs/`：规范、PRD、版本历史、业务域活文档与本地诊断日志目录

## 常用命令（Windows PowerShell 5.1）

- 全量纯逻辑单测：`cargo test --workspace`
- 指定 Crate 单测：`cargo test -p ergonkit-core`
- 静态检查门禁：`cargo clippy --workspace --all-targets -- -D warnings`
- Debug 构建：`cargo build --workspace`
- Release 单文件构建：`cargo build --release -p ergonkit-app`
- 产物门禁校验：`powershell -ExecutionPolicy Bypass -File .\scripts\verify-artifacts.ps1`

## 代码约定与修改红线

- **分层与 `unsafe` 隔离**：
  - `ergonkit-core` 强制 `#![forbid(unsafe_code)]`，严禁依赖 `windows` crate 或任何 OS IO，确保 100% 脱离 Win32 跑 `cargo test`。
  - 所有 Win32 / COM / Hook 的 `unsafe` 必须收敛在 `ergonkit-platform`，每段 `unsafe` 块须附中文 `// SAFETY:` 注释；COM 靠 `windows` crate 自动 `Drop`，裸句柄（`HANDLE`/`HHOOK`/`HBITMAP`/`HICON`）强制包装 RAII `Drop`，严禁裸 `CloseHandle`/`UnhookWindowsHookEx` 散落业务代码。
- **性能与低内存硬红线**：
  - 托盘静默态目标工作集 `< 10 MB`（上限 `< 15 MB`），空载 CPU 严格 `0%`（纯事件驱动，禁止 `sleep` 轮询）。
  - **严禁引入 WebView2、Electron、Chromium 或任何重型外部运行时**。
  - 截图结束、手势完成或设置窗关闭后，必须立即销毁 `HWND` / `ID2D1DeviceContext` / 大尺寸位图，并按策略调用 `IDXGIDevice3::Trim()` 归还显存。
- **钩子回调与防递归红线**：
  - `WH_MOUSE_LL` / `WH_KEYBOARD_LL` 回调预算 `< 0.05 ms`（上限 `< 0.5 ms`）：**严禁**调用 `OpenProcess`、`GetForegroundWindow`、写盘、阻塞锁或 UI 绘制，一律走预缓存原子快照 + 无锁 SPSC 队列。
  - 所有自发 `SendInput`（右键回放、手势按键、连点器点击）必须携带统一魔数 `ERGONKIT_INJECTED_TAG`，钩子回调命中立即无条件放行，杜绝自触发死循环。
- **多屏 DPI、时间与动效约束**：
  - 强制嵌入 `PerMonitorV2` 清单；所有坐标使用 `PhysicalPoint` / `DipRect` 强类型，正确支持副屏负坐标（`x < 0` 或 `y < 0`）。
  - 核心逻辑一律注入 `Clock` trait，禁止在 `ergonkit-core` 直接使用 `Instant::now()` / `SystemTime::now()`。
  - 动效统一读取 `ergonkit_core::motion::MotionConfig`，禁止随意硬编码超长慢速过渡。
- **日志与崩溃保护约束**：
  - 日志统一通过无锁有界 MPSC 通道异步写盘（队列满时仅丢弃 `TRACE/DEBUG` 并计入 `dropped_count`），永不阻塞 Hook/UI 线程；未捕获 Panic 必须先 `UnhookWindowsHookEx` 解锁鼠标再写崩溃日志至 `.logs/`（Release 必须保持 `panic = "unwind"`）。

## 迭代交付强制门禁（详规见 `.docs/code_regular.md`）

> 适用于功能开发、Bug 修复与架构重构交付；纯只读调研或文档整理按用户指令执行。

1. **文档同步与中文 Rustdoc**：涉及需求或架构变动时同步更新 `.docs/` PRD 与 `.docs/project/` 业务文档；新增或重构的核心模块/结构体/Trait 须保留规范中文注释（含 `@description`、`@author Ahxin`、`@date YYYY-MM-DD`）。
2. **SemVer 升版与倒序 Changelog**：验收通过后，按 Patch / Minor / Major 递增根目录 `Cargo.toml` 的 `version_code`（+1）与 `version`，并在 `.docs/version_lists.md` 顶部按高版本到低版本倒序追加记录。
3. **编译、单测与 PE 产物门禁**：`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、Debug/Release 编译零错误零警告，且 `scripts/verify-artifacts.ps1` 校验通过（PE `FileVersion`/`ProductVersion`、`PerMonitorV2` 清单、静态 CRT 无 `VCRUNTIME140.dll` 依赖、体积）；严禁提交任何签名证书（`*.pfx`/`*.p12`/`signing.properties`）。
4. **两段式本地 Git 提交**（默认不 `git push`）：第 1 笔提交全部业务代码、单测与文档（排除版本号升版）；第 2 笔单独提交根目录 `Cargo.toml` 的版本号升级，commit message 严格为 `vX.Y.Z`（若 `Cargo.toml` 含非版本号改动，先拆入第 1 笔）。
5. **最终回复必附可点击产物链接**：每次完成编译交付后，回复中必须列出 Debug 与 Release 可执行文件 `file:///` Markdown 链接：
   - `[Ergonkit.exe (Debug)](file:///d:/Code/projects/rust/Ergonkit/target/debug/Ergonkit.exe)`
   - `[Ergonkit.exe (Release)](file:///d:/Code/projects/rust/Ergonkit/target/release/Ergonkit.exe)`

## `.docs/project/` 业务文档索引

| 文档路径 | 覆盖业务域 | 什么时候该读它 |
| :--- | :--- | :--- |
| [.docs/project/win32-hooks-system.md](.docs/project/win32-hooks-system.md) | 托盘宿主、全局暂停、低级钩子、热键、多屏与 UAC 自愈 | 修改 `WH_MOUSE_LL` 线程、防递归标记、多屏负坐标、自启、休眠/锁屏自愈或 UIPI 提示 |
| [.docs/project/screenshot-pin.md](.docs/project/screenshot-pin.md) | 极速抓屏、窗口探测、轻量标注与桌面贴图 | 修改 DXGI/HDR/GDI 抓屏、标注与撤销重做、剪贴板导出或贴图交互 |
| [.docs/project/mouse-gesture.md](.docs/project/mouse-gesture.md) | 鼠标手势识别、右键仲裁、滚轮扩展、尾迹 HUD 与应用规则 | 修改轨迹/角度识别、死区回放、右键滚轮扩展、黑名单、DirectComposition 尾迹或动作映射 |
| [.docs/project/auto-clicker.md](.docs/project/auto-clicker.md) | 高精度鼠标连点器、抖动调度、急停与运行期迷你条 | 修改高分辨计时器循环、抖动算法、锁坐标/跟光标、急停热键或迷你悬浮条 |
| [.docs/project/settings-ui-diagnostics.md](.docs/project/settings-ui-diagnostics.md) | 纯原生 Fluent 设置页、配置迁移、无锁日志与安全诊断 | 修改 Win32 Mica + Direct2D 控件、配置迁移、异步日志、性能直方图或 `.logs/` 诊断报告 |
