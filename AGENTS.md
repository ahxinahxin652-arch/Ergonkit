# AGENTS.md — Ergonkit Windows 项目速查手册

> 纯本地离线、纯原生零外部依赖的 Windows 后台常驻效率工具集（单进程单文件 `Ergonkit.exe`），核心整合「极速截图与桌面贴图（Snipaste 级）+ 全局鼠标手势（WGestures 级）+ 高精度鼠标连点器」，以**极速响应、极低常驻内存、编译期内存安全与简洁原生 Fluent 美学**为第一技术原则。

## 技术栈与版本摘要

- **开发语言与工具链**：原生 Rust（`edition = "2021"`，目标工具链 `stable-x86_64-pc-windows-msvc`，复用本机 MSVC 链接器与 Windows SDK）
- **版本真源**：根目录 `Cargo.toml` 的 `[workspace.package].version` 与 `[workspace.metadata.ergonkit].version_code`；当前 `version_code = 1`、`version = "0.0.1"`（同步嵌入 `Ergonkit.exe` PE `VERSIONINFO`）
- **系统与图形栈**：微软官方 `windows` crate（`windows-rs`）直调 Win32 API、DXGI Desktop Duplication、Direct3D 11、Direct2D 1.1、DirectWrite、DirectComposition、WIC、UI Automation 与 `WH_MOUSE_LL` / `WH_KEYBOARD_LL`
- **纯原生 UI 方案**：零 WebView2、零浏览器内核、零外部运行时；统一采用 **Win32 原生窗口 + Win11 Mica 材质 + 自研 Direct2D/DirectWrite Fluent 微控件内核（`ergonkit-ui`）**，覆盖按需设置窗、截图标注工具栏、贴图交互浮层、手势尾迹 HUD 与连点迷你条；关闭窗口即销毁渲染资源并触发 `DXGI Trim`
- **零依赖分发配置**：`.cargo/config.toml` 默认对 `x86_64-pc-windows-msvc` 启用 `+crt-static` 静态链接 CRT，产出绿色单文件 `Ergonkit.exe`，目标电脑（Win10 1903+ / Win11）无需安装任何运行库或环境
- **日志与测试**：内置无锁 MPSC 环形缓冲异步日志管线（写入 `.logs/`，5 MB 滚动轮转）与三维度诊断快照；测试采用 Rust 原生 `cargo test`（纯逻辑零 Win32 依赖）+ `cargo clippy -- -D warnings` + `scripts/verify-artifacts.ps1`

## Cargo Workspace 与目录速览

项目采用多 Crate 物理隔离的 Cargo Workspace 结构，源码位于 `crates/`：

- `crates/ergonkit-core/`：**纯领域逻辑内核（强制 `#![forbid(unsafe_code)]`，严禁引入 `windows` crate）**
  - `common/`：强类型物理/逻辑坐标（`PhysicalPoint`/`DipRect`）、可注入测试时钟 `Clock`、配置 Schema（`AppConfig`）与 `ConfigMigrator`、结构化日志条目与诊断文本格式化器
  - `motion/`：全局统一动效规范 `MotionConfig` 与缓动曲线常量
  - `screenshot/`：多屏负坐标归一化、选区吸附几何、标注图元模型与 `UndoRedoStack`、贴图变换状态机
  - `gesture/`：轨迹降采样与角度量化识别器 `GestureRecognizer`、死区判定、进程黑名单与分应用规则匹配器 `GestureRuleEngine`
  - `clicker/`：连点器状态机 `ClickerStateMachine`、定频/确定性随机抖动 `IntervalScheduler` 与急停判定
- `crates/ergonkit-platform/`：**Win32 / DXGI / Direct2D / Hook 系统适配层（唯一允许 `unsafe` FFI 的边界）**
  - `win32/`：单实例互斥、开机自启（含任务计划免弹窗提权选项）、托盘图标与暗色适配菜单、全局热键、`SendInput` 封装、前景进程异步缓存 `ForegroundTracker`、原子写盘替换
  - `hooks/`：`WH_MOUSE_LL` / `WH_KEYBOARD_LL` 独立高优先级消息线程、无锁 SPSC 队列、RAII 自动卸载与异常兜底卸载
  - `graphics/`：D3D11 + DXGI Desktop Duplication 抓屏（含 HDR→SDR 色调映射与 GDI `BitBlt` 自动降级）、Direct2D 1.1 + DirectComposition 分层透明渲染、WIC 编解码与剪贴板 `CF_DIBV5`/PNG、UI Automation 探测
  - `diagnostics/`：无锁异步日志刷盘线程 `LogWriterThread`、QPC 性能直方图、工作集/私有字节/GDI/USER 句柄采样与 `.logs/` 诊断快照导出
- `crates/ergonkit-ui/`：**纯原生 Fluent 微控件与主题引擎**
  - `theme/`：跟随系统深/浅色、Win11 Mica / Win10 降级配色、DirectWrite 字体排版与 `MotionConfig` 消费层
  - `widgets/`：Toggle、Card、Button、Slider、HotkeyBox、Tabs、ScrollList 等轻量 Direct2D 原生控件（供设置页、截图工具栏与悬浮条共用）
- `crates/ergonkit-features/`：**业务编排层**
  - `screenshot/`：截图遮罩会话、窗口智能吸附、标注工具栏与悬浮贴图管理器 `PinWindowManager`
  - `gesture/`：手势捕获与右键回放仲裁控制器、DirectComposition 轨迹/HUD 浮层与动作执行器
  - `clicker/`：`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` + QPC 高精度连点线程、急停监听与迷你悬浮控制条
  - `settings/`：按需创建/销毁的原生设置窗口与诊断日志面板
- `crates/ergonkit-app/`：最终可执行产物 `Ergonkit.exe` 入口、资源清单绑定（`build.rs` 注入 `ergonkit.manifest` 与 `VERSIONINFO`）、模块装配与 Panic 安全卸载钩子
- `assets/manifests/`：`ergonkit.manifest`（`PerMonitorV2` + Win10/11 兼容 + `asInvoker`）
- `scripts/`：`verify-artifacts.ps1`（构建产物 PE 版本、清单、导入表与体积校验门禁脚本）
- `.docs/` & `.logs/`：全套架构规范、迭代 PRD、业务域活文档与本地诊断日志目录

## 常用构建、测试与校验命令

> 在 Windows PowerShell 5.1 下执行；尚未安装 Rust 工具链时先运行 `winget install Rustlang.Rustup` 并重启终端。

- 运行全量单元测试（纯逻辑秒级验证）：`cargo test --workspace`
- 运行指定 Crate 单测：`cargo test -p ergonkit-core`
- 静态代码与安全红线检查：`cargo clippy --workspace --all-targets -- -D warnings`
- 构建 Debug 可执行文件：`cargo build --workspace`
- 构建 Release 单文件可执行产物：`cargo build --release -p ergonkit-app`
- 执行发布前产物门禁校验：`powershell -ExecutionPolicy Bypass -File .\scripts\verify-artifacts.ps1`

## 代码约定与修改红线

- **物理分层与 `unsafe` 隔离红线**：
  - `ergonkit-core` 强制 `#![forbid(unsafe_code)]`，**严禁**依赖 `windows` crate 或任何 OS IO，确保 100% 脱离 Windows API 跑 `cargo test`。
  - 所有 Win32 / COM / Hook 的 `unsafe` 调用必须集中收敛在 `ergonkit-platform`，每段 `unsafe` 块须附带 `// SAFETY:` 中文安全不变量注释；COM 对象依托 `windows` crate 自动 `Drop`，裸 Win32 句柄（`HANDLE`/`HHOOK`/`HBITMAP`/`HICON`）强制包装 RAII `Drop` 类型，严禁裸 `CloseHandle`/`UnhookWindowsHookEx` 散落业务代码。
- **性能与低内存硬红线**：
  - 常驻静默托盘态目标工作集 `< 10 MB`（上限 `< 15 MB`），空载 CPU 严格 `0%`（纯事件驱动，禁止 `sleep` 轮询）。
  - **严禁引入 WebView2、Electron、Chromium 或任何重型外部运行时**。
  - 截图结束、手势完成或设置窗口关闭后，必须立即释放 `HWND` / `ID2D1DeviceContext` / 大尺寸位图，并按策略调用 `IDXGIDevice3::Trim()` 归还显存。
- **钩子回调与防递归红线**：
  - `WH_MOUSE_LL` / `WH_KEYBOARD_LL` 回调执行预算严格 `< 0.05 ms`（上限 `< 0.5 ms`）：**严禁**在回调内调用 `OpenProcess`、`GetForegroundWindow`、文件写盘、同步锁阻塞或 UI 绘制；全部走异步预缓存原子快照 + 无锁 SPSC 队列。
  - 所有自发 `SendInput`（右键原样回放、手势触发按键、连点器点击）必须携带统一魔数 `ERGONKIT_INJECTED_TAG`，钩子回调命中该标记立即无条件放行，杜绝自触发死循环。
- **多屏 DPI、时间与动效约束**：
  - 强制嵌入 `PerMonitorV2` 清单；所有坐标使用 `PhysicalPoint` / `DipRect` 强类型，正确支持副屏负坐标（`x < 0` 或 `y < 0`）。
  - 核心逻辑一律注入 `Clock` trait，禁止在 `ergonkit-core` 中直接散落 `Instant::now()` / `SystemTime::now()`。
  - 页面与浮层动效统一读取 `ergonkit_core::motion::MotionConfig`，禁止随意硬编码超长慢速过渡。
- **日志与安全诊断约束**：
  - 日志统一通过无锁有界 MPSC 通道异步写盘（队列满时仅丢弃低级别 `TRACE/DEBUG` 并计入 `dropped_count`），Hook 线程与 UI 线程永不因日志阻塞；发生未捕获 Panic 时必须先 `UnhookWindowsHookEx` 解锁鼠标再写崩溃日志至 `.logs/`。

## 迭代交付强制门禁（详规见 `.docs/code_regular.md`）

> 适用于功能开发、Bug 修复与架构重构交付；纯只读调研或文档整理按用户指令执行。

1. **文档同步与中文 Rustdoc 注释**：涉及需求或架构变动时同步更新 `.docs/` 最新 PRD 与 `.docs/project/` 对应业务域文档；新增或重构的核心模块/结构体/Trait 须保留规范中文注释（含 `@description`、`@author Ahxin`、`@date YYYY-MM-DD`）。
2. **SemVer 升版与倒序 Changelog**：迭代验证通过后，按 Patch / Minor / Major 递增根目录 `Cargo.toml` 的 `version_code`（+1）与 `version`，并在 `.docs/version_lists.md` 顶部按高版本到低版本倒序追加变更记录。
3. **测试、静态检查与 PE 产物校验门禁**：`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、Debug/Release 编译须零错误零警告通过，并运行 `scripts/verify-artifacts.ps1` 确认 PE `FileVersion`/`ProductVersion`、`PerMonitorV2` 清单、静态 CRT（无外部 `VCRUNTIME140.dll` 依赖）与体积指标全部达标；严禁提交任何签名证书（`*.pfx`/`*.p12`/`signing.properties`）。
4. **两段式本地 Git 提交**（默认不 `git push`）：第 1 笔提交所有业务代码、单测与文档（排除版本号升版改动）；第 2 笔单独提交根目录 `Cargo.toml` 的版本号升级，commit message 严格为 `vX.Y.Z`（若 `Cargo.toml` 含依赖变更，先将非版本号改动拆入第 1 笔）。
5. **最终交付必附可点击产物链接**：每次完成编译交付时，最终回复中必须直接列出本次产出的 Debug 与 Release 可执行文件可点击 `file:///` Markdown 链接（`[Ergonkit.exe (Debug)](file:///d:/Code/Project/MyTools/Ergonkit/target/debug/Ergonkit.exe)` 与 `[Ergonkit.exe (Release)](file:///d:/Code/Project/MyTools/Ergonkit/target/release/Ergonkit.exe)`）。

## `.docs/project/` 业务文档索引

| 文档路径 | 覆盖业务域 | 什么时候该读它 |
| :--- | :--- | :--- |
| [.docs/project/win32-hooks-system.md](.docs/project/win32-hooks-system.md) | 托盘宿主、低级钩子、全局热键、DPI/多屏与 UAC 自愈 | 修改 `WH_MOUSE_LL` 线程、防递归标记、多屏负坐标、开机自启、休眠/锁屏自愈或 UIPI 提示 |
| [.docs/project/screenshot-pin.md](.docs/project/screenshot-pin.md) | 极速抓屏、窗口探测、轻量标注与桌面贴图 | 修改 DXGI 抓屏、HDR 色调映射、GDI 降级、标注图元/撤销重做、剪贴板导出或贴图交互 |
| [.docs/project/mouse-gesture.md](.docs/project/mouse-gesture.md) | 鼠标手势识别、右键仲裁、尾迹 HUD 与应用规则 | 修改轨迹采样/角度识别、死区阈值、右键原样回放、黑名单匹配、DirectComposition 尾迹或动作映射 |
| [.docs/project/auto-clicker.md](.docs/project/auto-clicker.md) | 高精度鼠标连点器、抖动调度与急停保护 | 修改高分辨计时器循环、随机抖动算法、锁坐标/跟光标模式、急停热键或迷你悬浮控制条 |
| [.docs/project/settings-ui-diagnostics.md](.docs/project/settings-ui-diagnostics.md) | 纯原生 Fluent 设置页、配置迁移、无锁日志与安全诊断 | 修改 Win32 Mica + Direct2D 控件、配置 Schema 迁移、异步日志管线、性能直方图或 `.logs/` 诊断报告 |
