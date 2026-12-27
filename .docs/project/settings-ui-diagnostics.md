# 纯原生设置 UI、配置管理与三维度日志诊断域（Settings UI & Diagnostics）

## 业务职责与边界

- **负责**：Win32 原生窗口 + Win11 Mica 材质与深/浅色跟随、自研极简 Direct2D/DirectWrite Fluent 微控件内核（`ergonkit-ui`）、按需创建与销毁设置窗口（含五大配置页）、`config.json` Schema 校验/无损迁移/原子落盘与热重载，以及全链路无锁异步日志管线（`.logs/`）、QPC 性能直方图、内存/句柄安全采样与一键诊断快照导出。
- **不负责**：截图抓屏与贴图渲染（`screenshot-pin`）、低级鼠标钩子底层实现（`win32-hooks-system`）及连点器线程执行（`auto-clicker`）。

## 关键入口与核心数据模型

- **纯逻辑与配置层（`crates/ergonkit-core/src/common/` & `motion/`）**：
  - `config.rs`：`AppConfig`（含 `schema_version: u32`、常规、截图、手势规则表、连点器、日志级别配置）与 `ConfigMigrator`（向前兼容无损迁移）
  - `motion.rs`：`MotionConfig`（统一定义浮层渐入 `90 ms`、控件按压回弹 `120 ms`、标签页切换 `140 ms` 等干脆无拖影参数与三次贝塞尔曲线）
  - `log_model.rs`：`LogLevel`、`LogDomain`（8 域枚举）、定长零堆分配 `LogRecord`、`DiagnosticsFormatter`（纯文本诊断快照格式化，可全量单测）
- **纯原生 UI 微内核（`crates/ergonkit-ui/src/`）**：
  - `theme/fluent.rs`：`FluentTheme`（监听 `WM_SETTINGCHANGE` 自动切换系统浅色/深色、`DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW` 启用 Win11 Mica、Win10 自动降级柔和纯色底）
  - `widgets/`：`ToggleSwitch`、`SettingCard`、`FluentButton`、`Slider`、`HotkeyRecorder`、`NavSidebar`、`ScrollContainer`（全由 Direct2D 1.1 + DirectWrite 硬件抗锯齿绘制，**零 WebView2 / 零外部运行时**）
- **日志与诊断采集层（`crates/ergonkit-platform/src/diagnostics/`）**：
  - `async_logger.rs`：`AsyncLogger`（无锁有界 MPSC 环形缓冲 + 独立低优先级 `LogWriterThread` + `5 MB × 5` 自动轮转 + 动态原子 `AtomicU8` 日志级别热切换）
  - `perf_metrics.rs`：`PerfMetricsRegistry`（Hook 延迟对数分桶直方图 `P50/P95/P99`、抓屏耗时、连点漂移统计）
  - `mem_guard.rs`：`ResourceHealthSampler`（调用 `GetProcessMemoryInfo` / `GetGuiResources` / `GetProcessHandleCount` 采集工作集、私有字节、GDI/USER 对象数与句柄数，检测窗口关闭后是否净增泄露）
  - `snapshot_exporter.rs`：`DiagnosticsExporter`（输出 `.logs/ergonkit_diagnostics_YYYYMMDD_HHMMSS.txt`）

## 核心状态流转与跨组件链路

1. **按需设置窗生命周期（零常驻 UI 开销）**：
   - 用户点击托盘「设置」→ 若窗口已存在则激活置顶；否则创建 Win32 `HWND` + 启用 Win11 Mica/暗色标题栏 + 初始化设置窗专属 `ID2D1DeviceContext`（`< 25 ms`，记录 `[UI] settings_open_ms=...`）；
   - 修改任意设置项 → `AppConfig` 校验通过 → 写入 `config.json.tmp` → `FlushFileBuffers` → 原子替换 `config.json` → 立即同步热更新内存中的热键、手势规则或日志级别；
   - 关闭设置窗 → 销毁 `HWND`、释放 Direct2D 渲染目标与字体缓存 → 触发 `IDXGIDevice3::Trim()` → `ResourceHealthSampler` 记录关闭前后工作集与 GDI/USER 句柄差值至 `[UI]` 日志。
2. **三维度异步日志与安全兜底链路**：
   - 任意线程调用日志宏 → 原子检查当前级别过滤 → 组装栈上定长 `LogRecord` 压入无锁有界 MPSC 缓冲（`< 1 µs`；队列满时仅丢弃 `TRACE`/`DEBUG` 并原子递增 `dropped_count`，永不阻塞调用线程）；
   - `LogWriterThread` 批量刷新写入 `.logs/ergonkit_YYYYMMDD.log`，达到 `5 MB` 自动切割轮转；
   - 发生未捕获 Panic 时：Panic Hook 先解除全部低级钩子 → 同步写入 `.logs/ergonkit_crash_YYYYMMDD_HHMMSS.log`（含线程名、Panic 位置、回溯与最近内存态日志尾部）后安全退出。

## 特殊约束、边界条件与耦合点

- **绝对禁止引入 Web 引擎**：`ergonkit-ui` 严禁依赖 WebView2、Chromium、CEF 或任何 JS 引擎；所有设置页、截图工具栏与连点迷你条共享同一套轻量 Direct2D 微控件。
- **句柄与内存泄露自动红线**：每次开关重型窗口（设置页 / 截图遮罩）后，若连续 3 次采样发现 `gdi_objects` 或 `user_objects` 单调净增，自动写入 `[UI] level=ERROR suspected_handle_leak=true`，在开发阶段第一时间暴露资源未释放问题。
- **配置文件损坏自愈**：若 `config.json` 因外部编辑出现 JSON 语法错误，启动时自动将损坏文件备份为 `config.corrupted_YYYYMMDD_HHMMSS.json`、回退默认配置并记录 `[CONFIG] level=ERROR`，绝不导致程序启动闪退。
- **绿色便携与标准安装路径兼容**：检测到程序同目录存在 `.portable` 标记或处于开发目录时，配置与 `.logs/` 优先落在程序同级目录；否则默认落在 `%LOCALAPPDATA%\Ergonkit\`（开发期固定输出到仓库 `.logs/` 方便联调）。

## 待人工确认

1. 配置文件存放位置策略：在开发与绿色便携模式下直接存放于程序同级目录（便于拷贝带走与直接查看 `.logs/`），是否需要支持在设置页一键切换或打开数据目录？
2. 设置页「诊断与日志」面板中，实时展示「当前工作集内存 / 私有字节 / Hook P99 延迟 / GDI & USER 句柄数 / UIPI 提权状态」五个核心健康卡片，以及「日志级别切换 + 一键导出诊断报告 + 打开 `.logs/` 文件夹」，这组调试能力是否已完全覆盖你的排错需求？
