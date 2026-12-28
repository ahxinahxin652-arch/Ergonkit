# 高精度鼠标连点器域（Auto-Clicker）

## 业务职责与边界

- **负责**：高频/定频/随机抖动鼠标连点状态机管理、高精度等待计时器循环与漂移补偿、跟光标或锁定绝对坐标点击、次数/时长自动终止、双触发模式（Toggle 切换 / Hold 按住）、强制紧急急停保护与按需极简迷你悬浮控制条。
- **不负责**：底层全局热键注册与系统事件循环（`win32-hooks-system`）、鼠标手势轨迹识别（`mouse-gesture`）及持久化配置写盘（`settings-ui-diagnostics`）。

## 关键入口与核心数据模型

- **纯逻辑层（`crates/ergonkit-core/src/clicker/`）**：
  - `state_machine.rs`：`ClickerStateMachine`（`Idle` / `Running` / `EmergencyStopped`）、`ClickerConfig`（`MouseButton`: Left/Right/Middle，`ClickKind`: Single/Double，`TriggerMode`: Toggle/Hold，`TargetMode`: FollowCursor / FixedPoint(`PhysicalPoint`)，`StopCondition`: Unlimited / MaxClicks(`u64`) / MaxDurationMs(`u64`)）
  - `scheduler.rs`：`IntervalScheduler`（定频周期计算 + 可注入确定性 PRNG 的均匀/截断正态随机抖动计算，确保单元测试 100% 可复现；强制安全下限防止间隔为 `0 ms` 锁死系统）
- **业务编排层（`crates/ergonkit-features/src/clicker/`）**：
  - `engine.rs`：`ClickerEngine`（管理按需唤醒的连点工作线程、基于 `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` + `QueryPerformanceCounter` 漂移补偿、原子急停标志 `AtomicBool`、防卡键收尾保证）
  - `mini_bar.rs`：`ClickerMiniBar`（基于 `ergonkit-ui` Direct2D 绘制的极简置顶小胶囊，仅在连点器运行期间自动浮现展示实时点击计数、当前频率与一键急停按钮，停止后自动隐藏并销毁）

## 核心状态流转与跨组件链路

1. **启动链路**：
   - 用户按下连点热键（Toggle 模式）或按住热键（Hold 模式）→ `ClickerStateMachine` 校验参数并由 `Idle → Running`；
   - 唤醒连点工作线程，写入 `[CLICKER] state=Idle->Running button=... interval_ms=... jitter_ms=...` 日志；若开启了迷你状态条则显示 `ClickerMiniBar`。
2. **高精度执行循环**：
   - 每拍先原子检查取消标志、次数上限与时长上限；
   - 通过 `InputSynthesizer::send_click(button, kind, target_point)` 注入点击（强制写入 `ERGONKIT_INJECTED_TAG`，**鼠标手势钩子直接忽略，零互相打架**）；
   - 按 `IntervalScheduler` 计算下一拍目标 QPC 时间戳，使用 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` 等待剩余时间，统计实际触发漂移（`drift_us`）累计至诊断指标。
3. **正常停止与强制急停链路**：
   - 达到次数/时长上限、再次按下 Toggle 热键、松开 Hold 热键，或按下全局 `ESC` / 急停热键 → 原子标志立刻置位并触发内核事件瞬间打断计时器等待（`< 5 ms` 响应）；
   - 收尾阶段校验若上次 `Down` 已发出但未发 `Up`，强制补发 `Up` 彻底防止鼠标按键卡死；记录总点击次数与平均漂移至 `[CLICKER]` 日志。

## 特殊约束、边界条件与耦合点

- **不污染全局省电定时器**：严禁为了精度而常驻调用 `timeBeginPeriod(1)`（会拉高整机功耗并损害笔记本续航）；优先使用 Win10 1803+ 原生 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`，仅在极短间隔且不支持高分辨计时器的旧版环境按需短时降级。
- **最小安全间隔防误锁系统**：默认强制安全最小间隔下限（如 `10 ms`，即最高 100 CPS；可由用户在高级设置显式解锁至更低值并给出风险提示），防止误设 `1 ms` 导致桌面消息队列塞爆点不到停止按钮。
- **与鼠标手势及截图的互斥保护**：
  - 连点器运行期间发出的一切点击携带 `ERGONKIT_INJECTED_TAG`，绝不误触发鼠标手势；
  - 若用户触发截图热键，连点器自动立即安全暂停，防止在截图遮罩上疯狂误点。
- **锁定坐标与多屏 DPI**：锁定绝对坐标采用 `PhysicalPoint` 并按虚拟桌面全范围精确换算 `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`（`0..=65535`），确保副屏负坐标也能精准点击不偏移。

## 已确认产品决策

1. **热键与安全下限**：连点器默认启停热键设为 `F8`（`ESC` + `F8` 双重急停生效），并默认开启 `10 ms`（100 CPS）安全间隔下限保护。
2. **迷你悬浮控制条策略**：固定为**仅在连点器运行期间自动浮现，停止后自动隐藏并销毁**，不提供常驻固定模式，保持桌面极致清爽。
