# 系统宿主、低级钩子、热键与自愈域（Win32 Hooks & System）

## 业务职责与边界

- **负责**：单实例进程互斥、系统托盘图标与暗色适配菜单（顶层内置一键「全局暂停」开关，开启后立即解绑全部全局热键、灰显禁点托盘截图/贴图项并挂起后续手势与连点器）、全局热键注册与冲突检测、开机自启（含标准注册表与任务计划免 UAC 提权模式）、高优先级 `WH_MOUSE_LL` / `WH_KEYBOARD_LL` 钩子线程托管、无锁事件分发、前景进程异步追踪（`SetWinEventHook`）、`SendInput` 统一注入签名、多屏与 `PerMonitorV2` 虚拟桌面拓扑监听、系统休眠/锁屏/崩溃自愈与安全解钩。
- **不负责**：手势轨迹识别算法与规则匹配（`ergonkit-core::gesture`）、截图渲染与标注（`screenshot-pin`）、连点器节拍调度（`auto-clicker`）及设置界面绘制（`ergonkit-ui`）。

## 关键入口与核心数据模型

- **纯逻辑契约（`crates/ergonkit-core/src/common/`）**：
  - `coords.rs`：`PhysicalPoint`、`PhysicalRect`、`DipPoint`、`DipRect`、`MonitorInfo`（统一使用 `i32` 支持负虚拟坐标）
  - `clock.rs`：`Clock` trait（支持单测注入 `FakeClock`，核心逻辑禁止直接调系统时钟）
- **平台适配层（`crates/ergonkit-platform/src/win32/` & `hooks/`）**：
  - `single_instance.rs`：`SingleInstanceGuard`（基于 `CreateMutexW("Local\\Ergonkit.SingleInstance")`）
  - `tray.rs`：`TrayHost`（`Shell_NotifyIconW` 托盘驻留、顶层一键「全局暂停」开关联动原子暂停标志、任务栏重启 `TaskbarCreated` 自动重建图标）
  - `hotkey.rs`：`HotkeyManager`（`RegisterHotKey` 差量重绑与冲突错误回报）
  - `foreground.rs`：`ForegroundTracker`（主线程挂载 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` 异步解析进程名与完整性级别 `IntegrityLevel`，写入原子快照供 Hook 线程零耗时读取）
  - `input_synth.rs`：`InputSynthesizer`（封装 `SendInput`，统一写入 `ERGONKIT_INJECTED_TAG = 0x4552_474B_5441_4701`）
  - `hooks/hook_host.rs`：`LowLevelHookHost`（独立 `THREAD_PRIORITY_HIGHEST` 消息线程 + `UniqueHook` RAII `Drop` 守卫 + 无锁 SPSC 队列 + Panic 全局紧急解钩槽）
  - `autostart.rs`：`AutostartManager`（标准 `HKCU\...\Run` 与可选任务计划 `HIGHEST` 提权任务）

## 核心状态流转与跨组件链路

1. **冷启动与单实例链路**：`Ergonkit.exe` 启动 → 注册 Panic 安全钩子 → 获取 `SingleInstanceGuard`（若已存在则通知旧实例弹出提示并直接退出）→ 初始化异步日志与配置 → 注册托盘与热键 → 按配置按需激活 `LowLevelHookHost` → 进入主线程 Win32 事件循环（静默 `0%` CPU）。
2. **低级钩子零阻塞分发链路**：
   - OS 分发鼠标/键盘事件至 `LowLevelHookHost` 专用线程 → 记录 QPC 起始点；
   - 首检 `dwExtraInfo == ERGONKIT_INJECTED_TAG`：命中则立即 `CallNextHookEx` 放行；
   - 读 `ForegroundTracker` 原子快照判定黑名单/UIPI → 若需拦截或采样则写入无锁 SPSC 队列并触发主线程/工作线程唤醒事件；
   - 结束记录 QPC 耗时写入无锁直方图（超 `500 µs` 写一条 `WARN` 异步日志）。
3. **系统事件自愈链路**：
   - 监听 `WM_POWERBROADCAST(PBT_APMRESUMEAUTOMATIC)`（系统休眠唤醒）与 `WM_WTSSESSION_CHANGE(WTS_SESSION_UNLOCK)`（锁屏解锁）→ 校验钩子心跳并在必要时安全重建钩子与刷新 DXGI 输出；
   - 监听 `WM_DISPLAYCHANGE` / `WM_DPICHANGED` → 刷新多屏显示器拓扑缓存并广播给截图/贴图模块；
   - 监听 `TaskbarCreated` 广播消息 → Explorer 重启后自动恢复系统托盘图标。

## 特殊约束、边界条件与耦合点

- **绝对禁止在 Hook 回调内阻塞**：严禁出现 `OpenProcess`、`GetForegroundWindow`、互斥锁阻塞等待、堆大对象分配或同步文件写盘，确保绝不触发 Windows `LowLevelHooksTimeout` 静默剥离钩子。
- **RAII 与崩溃解锁铁律**：任何 Panic 或未处理异常必须第一时间在全局原子槽中调用 `UnhookWindowsHookEx` 释放全局鼠标/键盘钩子，再执行崩溃日志落盘，彻底杜绝鼠标假死。
- **UAC / UIPI 合规边界**：标准权限（Medium IL）下聚焦高权限窗口（High IL，如任务管理器）时，`ForegroundTracker` 将快照标记为 `is_elevated = true`；手势/连点自动记录 `UIPI_ELEVATED_TARGET` 而不做无效重试或报错弹窗。
- **负坐标与混合 DPI**：所有窗口位置、选区与显示器矩形均以虚拟桌面有符号物理像素（`i32`）为单一基准，仅在 Direct2D 文本/控件绘制阶段按目标显示器当前 DPI 换算 `Dip`。

## 已确认产品决策

1. **开机自启与提权策略**：默认采用标准用户权限（免 UAC 弹窗，兼容日常应用）；仅当用户需要控制管理员权限窗口时，在设置页手动开启“任务计划免弹窗提权自启”。
2. **托盘与设置页一键「全局暂停」**：开启「全局暂停」后，立即调用 `HotkeyManager::unbind` 释放全部全局热键（避免游戏/全屏应用或 IDE 的 `F1`/`F3` 被截获）、防御性拦截残留热键/托盘触发，并在托盘右键菜单灰显禁用「普通截图」「快速截图」「剪贴板贴图」（未来同样挂起手势与连点器）；关闭「全局暂停」后立即无感恢复已启用的全部热键。
