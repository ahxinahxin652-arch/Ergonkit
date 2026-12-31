# 纯原生设置 UI、配置管理与三维度日志诊断域（Settings UI & Diagnostics）

## 业务职责与边界

- **负责**：Win32 原生窗口 + Win11 Mica 材质与深/浅色跟随、自研极简 Direct2D/DirectWrite Fluent 微控件内核（`ergonkit-ui`）、按需创建与销毁设置窗口（含五大配置页）、`config.json` Schema 校验/无损迁移/原子落盘与热重载，以及全链路无锁异步日志管线（`.logs/`）、QPC 性能直方图、内存/句柄安全采样与一键诊断快照导出。
- **不负责**：截图抓屏与贴图渲染（`screenshot-pin`）、低级鼠标钩子底层实现（`win32-hooks-system`）及连点器线程执行（`auto-clicker`）。

## 关键入口与核心数据模型

- **纯逻辑与配置层（`crates/ergonkit-core/src/common/` & `motion/`）**：
  - `config.rs`：`AppConfig`（`CURRENT_SCHEMA_VERSION = 2`，含常规、`ThemeMode` 经典三态外观主题、`language: Option<AppLanguage>` 自动跟随系统/显式语言偏好、普通/快速截图与贴图三项可自定义热键、手势规则表、连点器、日志级别配置）、`HotkeySlot` 合法性/应用内冲突校验与 `ConfigMigrator`（v0/v1 → v2 向前无损迁移）
  - `i18n.rs`：`AppLanguage`（`en` / `zh-CN` / `zh-TW` / `ja` / `ko` 五语言 BCP-47 映射与默认回退英文）、`TextKey` 与单一连续内存池 `LocaleCatalog`（仅占 1 次堆分配 ~3 KB，零 `HashMap`；全进程共用 1 份 `Rc<RefCell<LocaleCatalog>>`，切语言即 Drop 释放旧 Arena）
  - `motion.rs`：`MotionConfig`（统一定义浮层渐入 `90 ms`、控件按压回弹 `120 ms`、标签页切换 `140 ms` 等干脆无拖影参数与三次贝塞尔曲线）
  - `log_model.rs`：`LogLevel`、`LogDomain`（8 域枚举）、定长零堆分配 `LogRecord`、`DiagnosticsFormatter`（纯文本诊断快照格式化，可全量单测）
- **纯原生 UI 微内核（`crates/ergonkit-ui/src/`）**：
  - `theme/mod.rs`：`FluentTheme`（支持 `ThemeMode::System / Light / Dark` 三态切换，浅色模式以 `#ECF4FD` 为基准向上延展更轻盈浅蓝侧边栏/卡片/按钮、向下延展柔和深蓝悬停/选中态，标题栏关闭按钮悬停 `HTCLOSE` 切为 `IDC_HAND` 手型指针，监听 `WM_SETTINGCHANGE` 同步 `DWMWA_USE_IMMERSIVE_DARK_MODE`）
  - `widgets/`：`draw_toggle_switch`、`draw_compact_setting_card`、`draw_segmented_control`（三态主题分段条）、`draw_dropdown_trigger` / `draw_dropdown_popup`（零额外 HWND 纯 Direct2D 下拉选择器，去除左侧蓝条改为柔和淡蓝选中胶囊）、`draw_link_button`（纯矢量外链图标）、`draw_micro_icon_button`（`22×22 DIP` 矢量目录/改名/清空/删除/确认微图标按钮）、`draw_radio_dot`、`draw_inline_text_input`（零子 HWND 纯 Direct2D 内联文本输入框，支持 `WM_CHAR` 中英文 IME 与超长输入尾随滚动）、`draw_vertical_scrollbar` / `ScrollBarMetrics`（按真实内容高度动态显隐与拖拽）、`draw_hotkey_recorder`、`paint_annotation_toolbar`、`draw_nav_item`（去除左侧蓝条，支持未开放页禁用态）、`draw_compact_metric_card`（全由软件 Direct2D + DirectWrite 抗锯齿绘制，单行文本统一启用 `DWRITE_TRIMMING_GRANULARITY_CHARACTER` 省略号与 `D2D1_DRAW_TEXT_OPTIONS_CLIP` 硬件裁剪彻底杜绝超宽溢出，复用 `TextFormatCache` 与 `utf16_scratch` 临时缓冲，按当前语言动态切换 DirectWrite 排版区域，**零 WebView2 / 零 D3D11 常驻**）
- **日志与诊断采集层（`crates/ergonkit-platform/src/diagnostics/`）**：
  - `async_logger.rs`：`AsyncLogger`（无锁有界 MPSC 环形缓冲 + 独立低优先级 `LogWriterThread` + `5 MB × 5` 自动轮转 + 动态原子 `AtomicU8` 日志级别热切换）
  - `perf_metrics.rs`：`PerfMetricsRegistry`（Hook 延迟对数分桶直方图 `P50/P95/P99`、抓屏耗时、连点漂移统计）
  - `mem_guard.rs`：`sample_resource_health`（调用 `GetProcessMemoryInfo` / `GetGuiResources` / `GetProcessHandleCount` 采集专用工作集、私有字节、GDI/USER 对象数与句柄数）+ `VisibleWindowLease` / `compact_process_heap` / `trim_working_set_if_idle` / `trim_after_heavy_session`（静默托盘态单次堆压缩+工作集修剪维持 `< 1.5 MB`；重型 GPU 截图/贴图会话归零时同样压缩堆并扫除驱动/WIC/UIA/LFH 死冷页，若轻量设置窗仍打开则自动投递保活重绘在 `< 1 ms` 仅拉回设置窗自身 ~10 MB 热页，彻底避免开窗态永久滞留 +5–10 MB 冷残骸）
  - `snapshot_exporter.rs`：`DiagnosticsExporter`（输出 `.logs/ergonkit_diagnostics_YYYYMMDD_HHMMSS.txt`）

## 核心状态流转与跨组件链路

1. **按需设置窗生命周期（固定 500×500 DIP 置顶、零常驻 UI 开销）**：
   - 用户点击托盘「设置」→ 若窗口已存在则激活置顶；否则按需创建固定 `500×500 DIP` 置顶无缩放 Win32 `HWND`（去除最小化/最大化按键，避免缩放引发软件后备缓冲重分配）+ 窄侧边栏（`122 DIP`，未开放的鼠标手势/连点页禁用且悬停显示 `IDC_NO`）+ 轻量软件 `D2dWindowSurface`（`< 25 ms`，记录 `[UI] settings_open_ms=...`）；
   - 仅当停留在「诊断与日志」页时通过 `FluentWindowHandle::set_timer(Some(2000))` 启用健康指标定时采样，切离诊断页即刻 `KillTimer` 归零定时唤醒；
   - 依据当前标签页真实内容高度与视口高度动态计算 `ScrollBarMetrics`：内容未超出视口时锁死 `scroll_y = 0` 且不渲染滚动条，超出视口时渲染极简圆角垂直滚动条并支持滚轮与鼠标拖拽滑块；
   - 修改任意设置项 → `AppConfig` 校验通过 → 写入 `config.json.tmp` → `FlushFileBuffers` → 原子替换 `config.json` → 立即同步生效（含主题模式即时刷新 DWM 标题栏、热键重绑与托盘菜单文案刷新、日志级别热切换）；
   - **快捷键捕获录制链路**：点击截图/快速截图/贴图任意 `HotkeyRecorder` → 立即调用 `HotkeyManager::suspend_all()` 临时挂起全局热键防止自触发 → 拦截 `WM_KEYDOWN` / `WM_SYSKEYDOWN`（支持 `Alt` 组合无蜂鸣）校验按键合法性、应用内冲突与系统占用探测（`probe_os_available`）→ 通过则落盘并 `resume_all()` 即时生效；失败则保留原绑定并在页面状态栏告警；按 `Esc`、点击空白、切页、窗口失焦（`WM_KILLFOCUS`）或关窗均自动取消录制并恢复原热键。
   - 「截图与贴图」页内置极简「贴图分组」原生管理卡片：精确对齐 `344 DIP` 卡片宽度（单选圆点 + 省略号裁剪组名 + 数量胶囊 + 4 枚 `22×22 DIP` 矢量微图标），支持切换分组、内联新建/重命名、打开分组目录、清空组内图片与删除自定义分组，并同步联动托盘右键二级分组菜单与悬停提示。
   - 关闭设置窗 → 销毁 `HWND`、释放 Direct2D 渲染目标与字体缓存 → 触发 `IDXGIDevice3::Trim()` → `ResourceHealthSampler` 记录关闭前后工作集与 GDI/USER 句柄差值至 `[UI]` 日志。
2. **三维度异步日志与安全兜底链路**：
   - 任意线程调用日志宏 → 原子检查当前级别过滤 → 组装栈上定长 `LogRecord` 压入无锁有界 MPSC 缓冲（`< 1 µs`；队列满时仅丢弃 `TRACE`/`DEBUG` 并原子递增 `dropped_count`，永不阻塞调用线程）；
   - `LogWriterThread` 批量刷新写入 `.logs/ergonkit_YYYYMMDD.log`，达到 `5 MB` 自动切割轮转；
   - 发生未捕获 Panic 时：Panic Hook 先解除全部低级钩子 → 同步写入 `.logs/ergonkit_crash_YYYYMMDD_HHMMSS.log`（含线程名、Panic 位置、回溯与最近内存态日志尾部）后安全退出。

## 特殊约束、边界条件与耦合点

- **绝对禁止引入 Web 引擎**：`ergonkit-ui` 严禁依赖 WebView2、Chromium、CEF 或任何 JS 引擎；所有设置页、截图工具栏与连点迷你条共享同一套轻量 Direct2D 微控件。
- **句柄与内存泄露自动红线**：每次开关重型窗口（设置页 / 截图遮罩）后，若连续 3 次采样发现 `gdi_objects` 或 `user_objects` 单调净增，自动写入 `[UI] level=ERROR suspected_handle_leak=true`，在开发阶段第一时间暴露资源未释放问题。
- **配置文件损坏自愈**：若 `config.json` 因外部编辑出现 JSON 语法错误，启动时自动将损坏文件备份为 `config.corrupted_YYYYMMDD_HHMMSS.json`、回退默认配置并记录 `[CONFIG] level=ERROR`，绝不导致程序启动闪退。
- **按需单语言资源与 PE 惰性分页隔离（`assets/locales/*.lang` + `ergonkit-app/build.rs` + `ergonkit-platform/src/win32/locale.rs`）**：
  - 5 套语言包（`en` / `zh-CN` / `zh-TW` / `ja` / `ko`）以独立文件存放，经 `rc.exe` 分别嵌入 PE `.rsrc` 节独立 `RT_RCDATA` 资源 ID（`201..=205`），亦支持程序目录 `locales/<code>.lang` 外置覆盖；
  - 启动按 `GetUserDefaultLocaleName` 自动匹配系统语言（无法识别回退 `English`），严格仅读取并解析当前选中的 1 种语言，未选中的其余 4 种语言由 Windows 惰性分页永不载入工作集与堆内存；切换语言原地替换共享 `LocaleCatalog` 并即时释放旧语言 Arena，同步刷新设置窗标题/DirectWrite 排版区域、托盘提示与菜单及贴图右键菜单。
- **绿色便携与模块化本地目录兼容（`crates/ergonkit-platform/src/win32/paths.rs`）**：
  - 开发期使用仓库根目录 `config.local.json`、`.logs/` 与 `data/pins/`；
  - 绿色便携包（由 `scripts/package-portable.ps1` 产出 `dist/Ergonkit-vX.Y.Z-win64-portable.zip`）或同目录存在 `.portable`/`config.json`/`data/` 且具备写权限时，全部文件自包含于程序同级目录（`config.json`、`logs/`、`data/pins/`）；
  - 若装入无写权限目录（如 `Program Files`），通过一次性可写探测自动无缝回退 `%LOCALAPPDATA%\Ergonkit\`，绝不因权限问题闪退。

## 已确认产品决策

1. **配置与数据目录策略**：开发与绿色便携模式下存放于程序同级目录，标准安装模式落在 `%LOCALAPPDATA%\Ergonkit\`，设置页支持一键打开数据/日志目录。
2. **诊断与日志面板**：设置页实时展示「当前工作集内存 / 私有字节 / Hook P99 延迟 / GDI & USER 句柄数 / UIPI 提权状态」五项核心健康卡片，并提供日志级别热切换、一键导出诊断报告与打开 `.logs/` 目录功能。
